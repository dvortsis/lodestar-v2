//! The index work of one suggestion, shared out over the search pool
//! (X-suggest-parallel).
//!
//! A suggestion counts several queries (a title each, a chip each) and
//! walks every segment's dictionary for a misspelt word. Its work is a
//! list of small jobs, one query or word in one segment, which half the
//! threads of tantivy's search executor take in turn ([`spread`]). So a
//! slow segment of one title doesn't hold up the next, and a suggestion,
//! which runs at every keystroke, leaves the other half of the pool to
//! the searches beside it.
//!
//! What each job finds doesn't depend on which thread runs it or when,
//! nor does what they add up to: a bounded count ([`up_to`]) stops early
//! only once its bound is reached, and the bound is what it answers then.

use std::sync::atomic::{AtomicUsize, Ordering};

use tantivy::query::{AllQuery, BooleanQuery, EnableScoring, Occur, Query, TermQuery, Weight};
use tantivy::{Executor, Searcher, SegmentReader, TERMINATED};

use crate::cancel::{self, CancelToken};
use crate::count::Matcher;
use crate::index::{Compiled, Result};

/// The threads of the search pool one suggestion takes at most: half of
/// them, and one at least.
fn pool_share(searcher: &Searcher) -> usize {
    match searcher.index().search_executor() {
        Executor::SingleThread => 1,
        Executor::ThreadPool(pool) => (pool.current_num_threads() / 2).max(1),
    }
}

/// Documents per step while counting up to a bound.
const CHUNK: u32 = 8192;

/// Runs `f` on every job, on at most [`pool_share`] threads of the
/// search pool, which start the jobs in order. The answers come in the
/// jobs' order.
pub(super) fn spread<J: Sync, R: Send>(
    searcher: &Searcher,
    cancel: &CancelToken,
    jobs: &[J],
    f: impl Fn(&J) -> tantivy::Result<R> + Sync,
) -> Result<Vec<R>> {
    cancel.check()?;
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    // The rebuild yields to this pass while it runs (X-rebuild-scale-cpu).
    let _running = crate::searching::SEARCHES.start();
    let next = AtomicUsize::new(0);
    let done = searcher
        .index()
        .search_executor()
        .map(
            |_| {
                let mut out = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else {
                        return Ok(out);
                    };
                    if cancel.is_stopped() {
                        return Err(cancel::interrupted());
                    }
                    out.push((i, f(job)?));
                }
            },
            0..jobs.len().min(pool_share(searcher)),
        )
        .map_err(|e| cancel::stopped_or(cancel, e))?;
    let mut done: Vec<(usize, R)> = done.into_iter().flatten().collect();
    done.sort_unstable_by_key(|(i, _)| *i);
    Ok(done.into_iter().map(|(_, r)| r).collect())
}

fn weight(searcher: &Searcher, q: &dyn Query) -> tantivy::Result<Box<dyn Weight>> {
    q.weight(EnableScoring::disabled_from_searcher(searcher))
}

/// `(query, segment)` for every query of `0..queries` in every segment, a
/// query's segments together.
fn jobs(searcher: &Searcher, queries: usize) -> Vec<(usize, &SegmentReader)> {
    (0..queries)
        .flat_map(|q| searcher.segment_readers().iter().map(move |r| (q, r)))
        .collect()
}

/// The matches of each query, counted up to its bound: a query's walks
/// stop soon after its bound is reached.
pub(super) fn up_to(
    searcher: &Searcher,
    queries: &[(Compiled, usize)],
    cancel: &CancelToken,
) -> Result<Vec<usize>> {
    let weights = queries
        .iter()
        .map(|(c, _)| weight(searcher, c.query.as_ref()))
        .collect::<tantivy::Result<Vec<_>>>()?;
    let found: Vec<AtomicUsize> = queries.iter().map(|_| AtomicUsize::new(0)).collect();
    spread(
        searcher,
        cancel,
        &jobs(searcher, queries.len()),
        |&(q, r)| {
            let (compiled, bound) = &queries[q];
            let short = || found[q].load(Ordering::Relaxed) < *bound;
            if !short() {
                return Ok(());
            }
            let mut m = Matcher::new(weights[q].as_ref(), r, compiled, cancel)?;
            let max = r.max_doc();
            let mut end = 0;
            while end < max && short() {
                end = end.saturating_add(CHUNK).min(max);
                let got = m.visit_until(end, &mut |_| {})?;
                found[q].fetch_add(got, Ordering::Relaxed);
            }
            Ok(())
        },
    )?;
    Ok(found
        .into_iter()
        .zip(queries)
        .map(|(n, (_, bound))| n.into_inner().min(*bound))
        .collect())
}

/// Every match of each query, exactly.
///
/// A value or a chip is one term under the base query, which leaves out
/// what a few more match (hidden, Adult, unverified). So where it can,
/// the count is the term's documents, which a segment without deletes
/// knows without reading them, less those it shares with what's left out
/// ([`Exact`]).
pub(super) fn exact(
    searcher: &Searcher,
    queries: &[Compiled],
    cancel: &CancelToken,
) -> Result<Vec<u64>> {
    let plans = queries
        .iter()
        .map(|c| Exact::of(searcher, c))
        .collect::<tantivy::Result<Vec<_>>>()?;
    let jobs = jobs(searcher, queries.len());
    let counts = spread(searcher, cancel, &jobs, |&(q, r)| {
        plans[q].count(&queries[q], r, cancel)
    })?;
    let mut out = vec![0; queries.len()];
    for ((q, _), n) in jobs.iter().zip(counts) {
        out[*q] += n;
    }
    Ok(out)
}

/// How a query is counted: what `all` matches, less what `out` does,
/// which is always part of it.
struct Exact {
    all: Box<dyn Weight>,
    known: Known,
    out: Option<Box<dyn Weight>>,
}

/// What a segment knows of `all`'s count without reading its matches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Known {
    /// It's one term: its documents, while none is deleted.
    Term,
    /// It's everything: the segment's documents.
    Everything,
    /// Its matches have to be read.
    No,
}

impl Exact {
    fn of(searcher: &Searcher, compiled: &Compiled) -> tantivy::Result<Exact> {
        let Some((all, out)) = split(compiled) else {
            return Ok(Exact {
                all: weight(searcher, compiled.query.as_ref())?,
                known: Known::No,
                out: None,
            });
        };
        let known = if all.is::<TermQuery>() {
            Known::Term
        } else if all.is::<AllQuery>() {
            Known::Everything
        } else {
            Known::No
        };
        let out = out
            .into_iter()
            .map(|q| (Occur::Should, q.box_clone()))
            .collect();
        let mut both = vec![(
            Occur::Must,
            Box::new(BooleanQuery::new(out)) as Box<dyn Query>,
        )];
        if known != Known::Everything {
            both.push((Occur::Must, all.box_clone()));
        }
        Ok(Exact {
            all: weight(searcher, all)?,
            known,
            out: Some(weight(searcher, &BooleanQuery::new(both))?),
        })
    }

    fn count(
        &self,
        compiled: &Compiled,
        r: &SegmentReader,
        cancel: &CancelToken,
    ) -> tantivy::Result<u64> {
        let walk = |w: &dyn Weight| -> tantivy::Result<u64> {
            let mut m = Matcher::new(w, r, compiled, cancel)?;
            Ok(m.visit_until(TERMINATED, &mut |_| {})? as u64)
        };
        let all = match self.known {
            Known::Everything => u64::from(r.num_docs()),
            Known::Term if !r.has_deletes() => u64::from(self.all.count(r)?),
            _ => walk(self.all.as_ref())?,
        };
        let out = self.out.as_deref().map_or(Ok(0), walk)?;
        Ok(all - out)
    }
}

/// `compiled` as one clause, or everything, and what the others leave out
/// of it. `None` when it isn't that: more than one clause drives it,
/// nothing is left out, or a range is left to check per document.
fn split(compiled: &Compiled) -> Option<(&dyn Query, Vec<&dyn Query>)> {
    if !compiled.filters.is_empty() || compiled.regex {
        return None;
    }
    let mut all: Option<&dyn Query> = None;
    let mut out = Vec::new();
    let clauses = compiled.query.downcast_ref::<BooleanQuery>()?.clauses();
    // With no required clause it would match nothing.
    if clauses.iter().all(|(o, _)| *o != Occur::Must) {
        return None;
    }
    for (occur, q) in clauses {
        match occur {
            Occur::MustNot => out.push(q.as_ref()),
            Occur::Must => match all_but(q.as_ref()) {
                Some(without) => out.extend(without),
                None if q.is::<AllQuery>() => {}
                None if all.is_none() => all = Some(only(q.as_ref())),
                None => return None,
            },
            Occur::Should => return None,
        }
    }
    (!out.is_empty()).then_some((all.unwrap_or(&AllQuery), out))
}

/// The clauses `q` leaves out of everything, when that's all it does
/// (`hidden:no` compiles so).
fn all_but(q: &dyn Query) -> Option<impl Iterator<Item = &dyn Query>> {
    let clauses = q.downcast_ref::<BooleanQuery>()?.clauses();
    let without = clauses.iter().filter(|(o, _)| *o == Occur::MustNot);
    // Left with no required clause it would match nothing.
    let both = without.clone().count() > 0 && without.clone().count() < clauses.len();
    (both
        && clauses.iter().all(|(o, q)| match o {
            Occur::MustNot => true,
            Occur::Must => q.is::<AllQuery>(),
            Occur::Should => false,
        }))
    .then(|| without.map(|(_, q)| q.as_ref()))
}

/// The clause of a union of one (an extension compiles so), else `q`.
fn only(q: &dyn Query) -> &dyn Query {
    match q.downcast_ref::<BooleanQuery>().map(BooleanQuery::clauses) {
        Some([(Occur::Should, one)]) => one.as_ref(),
        _ => q,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex, mpsc};
    use std::time::Duration;

    use tantivy::schema::Schema;

    use super::*;

    /// Closed until [`Gate::open`].
    #[derive(Default)]
    struct Gate(Mutex<bool>, Condvar);

    impl Gate {
        fn wait(&self) {
            let g = self.0.lock().unwrap();
            drop(self.1.wait_while(g, |open| !*open).unwrap());
        }

        fn open(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
    }

    /// An empty index whose searches run on `threads` threads.
    fn pool(threads: usize) -> Searcher {
        let mut index = tantivy::Index::create_in_ram(Schema::builder().build());
        index.set_multithread_executor(threads).unwrap();
        index.reader().unwrap().searcher()
    }

    #[test]
    fn answers_come_in_the_jobs_order() {
        let jobs: Vec<usize> = (0..1000).collect();
        for threads in [1, 2, 4] {
            let got = spread(&pool(threads), &CancelToken::new(), &jobs, |i| Ok(i * 3)).unwrap();
            assert_eq!(got, jobs.iter().map(|i| i * 3).collect::<Vec<_>>());
        }
    }

    /// While a suggestion holds its share of the pool, a search still gets
    /// a thread and finishes, on a pool of any size but one.
    #[test]
    fn a_search_runs_beside_a_suggestion() {
        for threads in [2, 3, 4] {
            let searcher = pool(threads);
            let share = pool_share(&searcher);
            assert!(share < threads);
            let (started, starts) = mpsc::channel();
            let gate = Gate::default();
            std::thread::scope(|s| {
                let (searcher, gate) = (&searcher, &gate);
                let typing = s.spawn(move || {
                    // Every job waits until the search is done.
                    spread(searcher, &CancelToken::new(), &[(); 8], |()| {
                        started.send(()).unwrap();
                        gate.wait();
                        Ok(())
                    })
                });
                for _ in 0..share {
                    starts.recv_timeout(Duration::from_secs(30)).unwrap();
                }
                let (done, search) = mpsc::channel();
                s.spawn(move || {
                    let run = searcher
                        .index()
                        .search_executor()
                        .map(|i: usize| Ok(i), 0..8);
                    done.send(run.unwrap().len()).unwrap();
                });
                let searched = search.recv_timeout(Duration::from_secs(30));
                // No more than its share had started meanwhile.
                let more = starts.try_recv().is_ok();
                gate.open();
                assert_eq!(typing.join().unwrap().unwrap().len(), 8);
                assert_eq!(searched, Ok(8), "{threads} threads");
                assert!(!more, "{threads} threads");
            });
        }
    }

    /// Once the token stops, each thread ends with the job it's on, and
    /// the pass says why it ended.
    #[test]
    fn a_stopped_pass_starts_no_more_jobs() {
        let searcher = pool(4);
        let cancel = CancelToken::new();
        let ran = AtomicUsize::new(0);
        let jobs = [(); 1000];
        let got = spread(&searcher, &cancel, &jobs, |()| {
            // Every job from the eleventh on stops it, so none depends on
            // when another thread sees it stopped.
            if ran.fetch_add(1, Ordering::SeqCst) >= 10 {
                cancel.cancel();
            }
            Ok(())
        });
        assert!(matches!(got, Err(crate::Error::Cancelled)));
        assert!(ran.into_inner() <= 10 + pool_share(&searcher));
    }
}
