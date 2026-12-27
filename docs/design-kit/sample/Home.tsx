import { CheckCircleIcon, ChevronRightIcon, DatabaseIcon, DownloadIcon, GridIcon, plural, ProgressBar, QueueIcon, shortCount, SpeedLine, ZapIcon, BookmarkIcon, type Speed } from "../ui";
import type { PageId } from "./App";
import type { Source, Task } from "./data";
import { TaskState } from "./Tasks";

/** A picture for the banner. It has no background of its own, because each skin draws one. */
const HeroArt = () => <svg className="hero-art" viewBox="0 0 320 208" width="320" height="208" aria-hidden="true">
  <g strokeWidth="4" strokeLinejoin="round" stroke="#1b2036">
    <rect x="20" y="58" width="128" height="96" rx="12" fill="#c9a2ff" transform="rotate(-9 84 106)" />
    <rect x="172" y="50" width="128" height="96" rx="12" fill="#7fe0f0" transform="rotate(8 236 98)" />
    <rect x="88" y="36" width="148" height="112" rx="14" fill="#fff" />
    <path d="M100 130l34-42 26 28 20-20 44 34z" fill="#ff9a3d" /><circle cx="196" cy="66" r="12" fill="#ffd23f" />
    <path d="M72 200h180l12-46H60z" fill="#3a4266" />
  </g></svg>;

export function Home({ go, sources, tasks, speed, working, rate }: { go: (page: PageId) => void; sources: readonly Source[]; tasks: readonly Task[]; speed: Speed; working: boolean; rate: string }) {
  const failed = sources.find(source => source.state === "failed"), active = sources.filter(source => source.state === "syncing");
  const running = tasks.filter(task => task.state === "running").length, waiting = tasks.filter(task => task.state === "queued").length;
  const read = sources.reduce((sum, source) => sum + source.done, 0);
  return <div className="home-page">
    <section className="home-hero" aria-labelledby="hero-title">
      <div className="hero-copy"><h2 id="hero-title">One line that says what this is for.</h2>
        <p>One sentence with the three things that people do here. Then the way to the first of them.</p>
        <div className="row-inline hero-actions"><button type="button" className="primary-btn" onClick={() => go("library")}><GridIcon size={18} />Open the library</button>
          <button type="button" onClick={() => go("sources")}><DatabaseIcon size={18} />Manage sources</button></div></div>
      <HeroArt />
    </section>
    {failed && <div className="next-step" role="note"><ZapIcon /><p>One source needs you: {failed.name}</p>
      <button type="button" className="primary-btn" onClick={() => go("sources")}>Look at it</button></div>}
    <section className="panel live-panel" aria-label="Sync">
      <div className="panel-heading"><h2>Sync</h2><span className="live-panel-state">{working ? `Reading ${plural(active.length, "source")}` : "Nothing is being read"}</span>
        <button type="button" className="link-button" onClick={() => go("sources")}>Open Sources <ChevronRightIcon size={16} /></button></div>
      <dl className="live-figures">
        <div><dt>Speed</dt><dd>{working ? rate : "–"}</dd>{working && <dd className="live-line"><SpeedLine points={speed.points} /></dd>}</div>
        <div><dt>Read in all</dt><dd>{read.toLocaleString()} <small>items</small></dd></div>
        <div><dt>New from this sync</dt><dd>{(active[0]?.fresh ?? 0).toLocaleString()}</dd></div>
      </dl>
      <ul className="live-rows">{active.map(source => { const share = Math.floor(source.step![0] / source.step![1] * 100);
        return <li key={source.id}><button type="button" onClick={() => go("sources")}><strong>{source.name}</strong>
          <span className="live-bar"><ProgressBar value={share} state={working ? "active" : "paused"} label={`Sync of ${source.name}`} /><span>{share}%</span></span>
          <span className="live-row-count">{shortCount(source.step![0])} of {shortCount(source.step![1])}</span><small>+{source.fresh} new</small></button></li>; })}</ul>
    </section>
    <div className="home-cards">
      <article className="home-card" data-state="ok"><header><span className="home-card-icon"><CheckCircleIcon /></span><h2>Accounts</h2></header>
        <p className="home-figure">2<small> of 2 connected</small></p><p className="muted">Ready to read your sources.</p>
        <button type="button" className="link-button" onClick={() => go("settings")}>Account settings <ChevronRightIcon size={16} /></button></article>
      <article className="home-card" data-state={failed ? "attention" : undefined}><header><span className="home-card-icon"><DatabaseIcon /></span><h2>Sources</h2></header>
        <p className="home-figure">{sources.length}<small> in all</small></p><p className="muted">{failed ? "One of them could not be read." : "All of them are up to date."}</p>
        <button type="button" className="link-button" onClick={() => go("sources")}>Open Sources <ChevronRightIcon size={16} /></button></article>
      <article className="home-card"><header><span className="home-card-icon"><DownloadIcon /></span><h2>Tasks</h2></header>
        <p className="home-figure">{running}<small> active · {waiting} waiting</small></p><p className="muted">Copies are kept on this device.</p>
        <button type="button" className="link-button" onClick={() => go("tasks")}>Open Tasks <ChevronRightIcon size={16} /></button></article>
    </div>
    <div className="home-columns">
      <section className="panel"><div className="panel-heading"><h2>Recent activity</h2><button type="button" className="link-button" onClick={() => go("tasks")}>Open Tasks <ChevronRightIcon size={16} /></button></div>
        <ul className="activity-list">{tasks.map(task => <li key={task.id}><button type="button" onClick={() => go("tasks")}><span className="job-kind-icon" aria-hidden="true"><DownloadIcon /></span>
          <span className="activity-text"><strong>{task.name}</strong><small>{task.error ?? task.about}</small></span><TaskState state={task.state} /></button></li>)}</ul></section>
      <section className="panel"><div className="panel-heading"><h2>Saved views</h2></div>
        <dl className="mini-stats"><div><dt><BookmarkIcon size={18} />Saved searches</dt><dd>3</dd></div><div><dt><QueueIcon size={18} />With new items</dt><dd>1</dd></div></dl></section>
    </div>
  </div>;
}
