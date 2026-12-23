//! An index as an older build left it, served as during a rebuild.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lodestar_search::{IndexVersion, SearchHandle, Serving, ServingConfig};
use lodestar_store::Store;

/// Fields an older build's schemas didn't have: (torrent index, file
/// index).
pub type Older<'a> = (&'a [&'a str], &'a [&'a str]);

/// Serves the index at `root` (of the store at `db`) without `older`'s
/// fields, as during a rebuild: the older index answers while the rebuild
/// of this build's waits to start, until the handle drops.
pub fn serve_older(root: &Path, db: &Path, store: &mut Store, older: Older<'_>) -> SearchHandle {
    let current = lodestar_search::index_dir(root);
    let old = IndexVersion {
        schema: IndexVersion::CURRENT.schema - 1,
        ..IndexVersion::CURRENT
    };
    rewrite_older(&current, &root.join(old.dir_name()), store, older);
    std::fs::remove_dir_all(&current).unwrap();
    let config = ServingConfig {
        hold_before_start: Some(Arc::new(AtomicBool::new(true))),
        ..ServingConfig::default()
    };
    SearchHandle::serving(Arc::new(
        Serving::open_or_rebuild(root, db, config).unwrap(),
    ))
}

/// Writes the index under `from` again at `dir`, without `older`'s
/// fields (see [`serve_older`]), as search's own rebuild tests build a v5
/// index.
fn rewrite_older(from: &Path, dir: &Path, store: &mut Store, older: Older<'_>) {
    use lodestar_search::tokenizer::{NAME_TOKENIZER, NameTokenizer};
    use tantivy::TantivyDocument;
    use tantivy::schema::Schema;
    let without = |current: &Schema, drop: &[&str]| {
        let mut b = Schema::builder();
        for (_, entry) in current.fields() {
            if !drop.contains(&entry.name()) {
                b.add_field(entry.clone());
            }
        }
        b.build()
    };
    let payload = |d: &Path| {
        tantivy::Index::open_in_dir(d)
            .unwrap()
            .load_metas()
            .unwrap()
            .payload
            .unwrap()
    };
    let files_dir = dir.join("files");
    let (torrent_payload, file_payload) = (payload(from), payload(&from.join("files")));
    std::fs::create_dir_all(&files_dir).unwrap();
    let (schema, fields) = lodestar_search::schema::build();
    let (file_schema, file_fields) = lodestar_search::files::schema();
    let old = without(&schema, older.0);
    let old_files = without(&file_schema, older.1);
    let index = tantivy::Index::create_in_dir(dir, old.clone()).unwrap();
    let files = tantivy::Index::builder()
        .schema(old_files.clone())
        .settings(lodestar_search::files::settings())
        .create_in_dir(&files_dir)
        .unwrap();
    let map = |from: &Schema, to: &Schema, d: TantivyDocument| {
        let mut out = TantivyDocument::new();
        for (f, v) in d.field_values() {
            if let Ok(g) = to.get_field(from.get_field_name(f)) {
                out.add_field_value(g, v);
            }
        }
        out
    };
    let writer = |i: &tantivy::Index| {
        i.tokenizers()
            .register(NAME_TOKENIZER, NameTokenizer::default());
        i.tokenizers().register(
            lodestar_search::schema::TRIGRAM_TOKENIZER,
            lodestar_search::schema::trigram_analyzer(),
        );
        i.writer::<TantivyDocument>(15 << 20).unwrap()
    };
    let (mut w, mut fw) = (writer(&index), writer(&files));
    for id in store.ids_after(0, 100_000).unwrap() {
        let row = store.torrent(id).unwrap().unwrap();
        let tree = store.files(id).unwrap().unwrap();
        let doc = lodestar_search::TorrentDoc::new(&row, &tree).to_document(&fields);
        w.add_document(map(&schema, &old, doc)).unwrap();
        for d in lodestar_search::files::file_docs(
            id as u64,
            &tree,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        ) {
            fw.add_document(map(&file_schema, &old_files, d.to_document(&file_fields)))
                .unwrap();
        }
    }
    for (w, p) in [(&mut fw, &file_payload), (&mut w, &torrent_payload)] {
        let mut prepared = w.prepare_commit().unwrap();
        prepared.set_payload(p);
        prepared.commit().unwrap();
    }
}
