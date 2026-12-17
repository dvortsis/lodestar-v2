//! `/collections` (§7, §10.5): named, ordered lists of torrents.
//!
//! **Visibility (content safety):** every torrent goes through
//! [`crate::discover::withheld`] (via [`crate::user_items::shown_row`] and
//! [`crate::user_items::visible`]). Every count returned counts visible
//! entries only, so a collection's `items` never reveals an Adult
//! torrent that is hidden. The store counts and pages shown entries in
//! SQL with the same rule (`Store::collections_shown`; a test holds the
//! two equal), so a list or page costs one query, not a lookup per entry.
//!
//! **Caps** (APIFEAT-05): the store keeps at most 1,000 collections,
//! 10,000 entries in one and 100,000 across all of them
//! (`Store::MAX_COLLECTIONS` and its neighbours): a create or add past one
//! is a `409` and changes nothing.

use std::collections::HashSet;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use lodestar_classify::ContentType;
use lodestar_store::{Collection, Error as StoreError, Store};
use utoipa::OpenApi;

use crate::dto::auth::OkResponse;
use crate::dto::collections::{
    CollectionCreate, CollectionEntry, CollectionPage, CollectionPatch, CollectionQuery,
    CollectionSummary, CollectionsQuery, HashList,
};
use crate::dto::error::ErrorEnvelope;
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{Json as JsonBody, Path, Query, same_origin_json};
use crate::user_items::{
    clean_note, hash_of, hit_row, invalid, not_found, shown_row, user_data, visible,
};
use crate::{ApiState, auth, unix_now};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(list, create, get_one, patch, remove, add_items, remove_items, reorder))]
pub(crate) struct ApiDoc;

const MAX_LIMIT: usize = 200;
const DEFAULT_LIMIT: usize = 50;
/// Entries read from the store at a time.
const BATCH: usize = 200;
/// Hashes in one add, remove or reorder.
const MAX_HASHES: usize = 500;

pub fn routes() -> Router<ApiState> {
    auth::protected(
        Router::new()
            .route("/collections", get(list).post(create))
            .route(
                "/collections/{id}",
                get(get_one).patch(patch).delete(remove),
            )
            .route("/collections/{id}/items", post(add_items))
            .route("/collections/{id}/items/remove", post(remove_items))
            .route("/collections/{id}/order", put(reorder)),
    )
}

fn collection_not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "collection_not_found",
        "There's no collection with that id.",
    )
}

/// Every entry in order, shown or not.
fn all_entries(store: &Store, id: i64) -> ApiResult<Vec<lodestar_store::CollectionItem>> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = store.collection_items(id, after, BATCH).map_err(internal)?;
        let end = page.len() < BATCH;
        after = page.last().map(|i| i.position);
        out.extend(page);
        if end {
            return Ok(out);
        }
    }
}

/// The content type the store leaves out of shown entries: Adult's,
/// unless shown.
fn hidden_type(adult: bool) -> Option<u8> {
    (!adult).then(|| ContentType::Adult.code())
}

/// A collection whose `items` counts its shown entries (the only count
/// the API returns), as the store's `*_shown` reads give it.
fn summary(c: Collection) -> CollectionSummary {
    CollectionSummary {
        created_at: c.created_at,
        id: c.id,
        items: c.items,
        name: c.name,
        note: c.note,
        updated_at: c.updated_at,
    }
}

fn summary_of(store: &Store, id: i64, hidden: bool, adult: bool) -> ApiResult<CollectionSummary> {
    store
        .collection_shown(id, hidden, hidden_type(adult))
        .map_err(internal)?
        .map(summary)
        .ok_or_else(collection_not_found)
}

/// The ids of a collection's shown entries.
fn shown_ids(store: &Store, id: i64, hidden: bool, adult: bool) -> ApiResult<HashSet<i64>> {
    // Every one: a store written before the caps may hold more than
    // `Store::MAX_COLLECTION_ENTRIES` in one collection.
    Ok(store
        .collection_shown_items(id, 0, usize::MAX, hidden, hidden_type(adult))
        .map_err(internal)?
        .into_iter()
        .map(|i| i.torrent_id)
        .collect())
}

/// 1–500 hashes, each parsed; the error names `hashes`.
fn hashes(list: &HashList) -> ApiResult<Vec<lodestar_metainfo::InfoHash>> {
    if list.hashes.is_empty() || list.hashes.len() > MAX_HASHES {
        return Err(bad_count());
    }
    parse_all(list)
}

fn bad_count() -> ApiError {
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_value",
        "Send 1 to 500 info hashes.",
    )
    .field("hashes")
}

fn parse_all(list: &HashList) -> ApiResult<Vec<lodestar_metainfo::InfoHash>> {
    list.hashes
        .iter()
        .map(|h| hash_of(h).map_err(|e| e.field("hashes")))
        .collect()
}

fn too_many_collections() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "too_many_collections",
        "You have the most collections Lodestar keeps (1,000); delete one first.",
    )
}

fn collection_full() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "collection_full",
        "A collection holds at most 10,000 torrents, and all collections 100,000 together; remove some first.",
    )
    .field("hashes")
}

fn store_error(e: StoreError, field: &'static str) -> ApiError {
    match e {
        StoreError::NotFound("collection") => collection_not_found(),
        StoreError::NotFound(_) => not_found().field("hashes"),
        StoreError::Full("collections") => too_many_collections(),
        StoreError::Full(_) => collection_full(),
        e => invalid(e, field),
    }
}

/// Every collection, most recently changed first, with the number of
/// entries search would show.
#[utoipa::path(
    operation_id = "listCollections",
    get,
    path = "/collections",
    tag = "library",
    params(CollectionsQuery),
    responses(
        (status = 200, body = Vec<CollectionSummary>),
        (status = 400, body = ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once) or `bad_parameter` (`hidden` isn't a boolean). Each names the parameter at fault in `field` where there is one."),
    )
)]
pub(crate) async fn list(
    State(s): State<ApiState>,
    Query(p): Query<CollectionsQuery>,
) -> ApiResult<Json<Vec<CollectionSummary>>> {
    let adult = s.adult.shown();
    let hidden = p.hidden.unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        let store = s.reader.lock().expect("reader lock");
        let all = store
            .collections_shown(hidden, hidden_type(adult))
            .map_err(internal)?;
        Ok(Json(all.into_iter().map(summary).collect()))
    })
    .await
    .map_err(internal)?
}

/// Makes a collection.
#[utoipa::path(
    operation_id = "createCollection",
    post,
    path = "/collections",
    tag = "library",
    request_body = CollectionCreate,
    responses(
        (status = 201, body = CollectionSummary),
        (status = 409, body = ErrorEnvelope, description = "`too_many_collections`: there are 1,000 collections already."),
        (status = 422, body = ErrorEnvelope, description = "`invalid_value`: the name or note isn't allowed."),
    )
)]
pub(crate) async fn create(
    State(s): State<ApiState>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CollectionCreate>,
) -> ApiResult<(StatusCode, Json<CollectionSummary>)> {
    same_origin_json(&headers)?;
    let writer = user_data(&s)?;
    let name = body.name.trim().to_string();
    let note = body.note.as_deref().map(clean_note);
    tokio::task::spawn_blocking(move || {
        let mut store = writer.lock().expect("user data lock");
        let id = store
            .create_collection(&name, note.as_deref(), unix_now())
            .map_err(|e| match e {
                StoreError::Full(_) => too_many_collections(),
                e => invalid(e, "name"),
            })?;
        let c = summary_of(&store, id, false, false)?;
        Ok((StatusCode::CREATED, Json(c)))
    })
    .await
    .map_err(internal)?
}

/// A collection and a page of its entries in order. Entries search
/// wouldn't show are skipped (a page is full unless the collection ends)
/// and `items` counts the ones it would.
#[utoipa::path(
    operation_id = "getCollection",
    get,
    path = "/collections/{id}",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id."), CollectionQuery),
    responses(
        (status = 200, body = CollectionPage),
        (status = 400, body = ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once) or `bad_parameter` (a value of the wrong type: `after`, `hidden` or `limit`). Each names the parameter at fault in `field` where there is one."),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`."),
    )
)]
pub(crate) async fn get_one(
    State(s): State<ApiState>,
    Path(id): Path<i64>,
    Query(p): Query<CollectionQuery>,
) -> ApiResult<Json<CollectionPage>> {
    let adult = s.adult.shown();
    let hidden = p.hidden.unwrap_or(false);
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    tokio::task::spawn_blocking(move || {
        let store = s.reader.lock().expect("reader lock");
        let c = store
            .collection_shown(id, hidden, hidden_type(adult))
            .map_err(internal)?
            .ok_or_else(collection_not_found)?;
        let items = c.items;
        // Positions are the page's own: the 1-based place among the
        // entries shown, so neither a position nor `next_after` reveals
        // how many were left out. The store pages by that place.
        let skip = usize::try_from(p.after.unwrap_or(0).max(0)).unwrap_or(usize::MAX);
        let page = store
            .collection_shown_items(id, skip, limit, hidden, hidden_type(adult))
            .map_err(internal)?;
        let mut entries = Vec::with_capacity(page.len());
        for item in page {
            // The SQL rule and this one are the same (a test holds them
            // so). A row that changed between the two reads is skipped,
            // and the places after it on this page follow the new state,
            // as the next page's skip does.
            let Some((row, e)) = shown_row(&store, item.torrent_id, hidden, adult)? else {
                continue;
            };
            let ordinal = skip.saturating_add(entries.len()).saturating_add(1);
            entries.push(CollectionEntry {
                added_at: item.added_at,
                position: i64::try_from(ordinal).unwrap_or(i64::MAX),
                torrent: hit_row(&store, s.hot.as_deref(), &row, e)?,
            });
        }
        let shown = skip.saturating_add(entries.len());
        let next_after = (usize::try_from(items).unwrap_or(usize::MAX) > shown
            && !entries.is_empty())
        .then(|| i64::try_from(shown).unwrap_or(i64::MAX));
        Ok(Json(CollectionPage {
            created_at: c.created_at,
            entries,
            id: c.id,
            items,
            name: c.name,
            next_after,
            note: c.note,
            updated_at: c.updated_at,
        }))
    })
    .await
    .map_err(internal)?
}

/// Renames a collection or changes its note; absent leaves a field as it
/// is, and `note: null` removes the note.
#[utoipa::path(
    operation_id = "patchCollection",
    patch,
    path = "/collections/{id}",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id.")),
    request_body = CollectionPatch,
    responses(
        (status = 200, body = CollectionSummary),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`."),
        (status = 422, body = ErrorEnvelope, description = "`invalid_value`: the name or note isn't allowed."),
    )
)]
pub(crate) async fn patch(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    JsonBody(body): JsonBody<CollectionPatch>,
) -> ApiResult<Json<CollectionSummary>> {
    same_origin_json(&headers)?;
    let writer = user_data(&s)?;
    let adult = s.adult.shown();
    tokio::task::spawn_blocking(move || {
        let mut store = writer.lock().expect("user data lock");
        let current = store
            .collection(id)
            .map_err(internal)?
            .ok_or_else(collection_not_found)?;
        if body.name.is_some() || body.note.is_some() {
            let name = body
                .name
                .as_deref()
                .map_or(current.name.clone(), |n| n.trim().to_string());
            let note = match &body.note {
                Some(n) => n.as_deref().map(clean_note),
                None => current.note.clone(),
            };
            if !store
                .update_collection(id, &name, note.as_deref(), unix_now())
                .map_err(|e| invalid(e, "name"))?
            {
                return Err(collection_not_found());
            }
        }
        summary_of(&store, id, false, adult).map(Json)
    })
    .await
    .map_err(internal)?
}

/// Deletes a collection (not the torrents in it).
#[utoipa::path(
    operation_id = "deleteCollection",
    delete,
    path = "/collections/{id}",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id.")),
    responses(
        (status = 200, body = OkResponse),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`."),
    )
)]
pub(crate) async fn remove(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<Json<OkResponse>> {
    same_origin_json(&headers)?;
    let writer = user_data(&s)?;
    tokio::task::spawn_blocking(move || {
        let deleted = writer
            .lock()
            .expect("user data lock")
            .delete_collection(id)
            .map_err(internal)?;
        if deleted {
            Ok(Json(OkResponse::OK))
        } else {
            Err(collection_not_found())
        }
    })
    .await
    .map_err(internal)?
}

/// Adds torrents to the end of a collection; ones already in it stay
/// where they are. All or nothing: a hash that is unknown, or that search
/// wouldn't show, is the one `404 torrent_not_found` (`field: "hashes"`)
/// and nothing is added.
#[utoipa::path(
    operation_id = "addToCollection",
    post,
    path = "/collections/{id}/items",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id.")),
    request_body = HashList,
    responses(
        (status = 200, body = CollectionSummary),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`, or `torrent_not_found` with `field: \"hashes\"`."),
        (status = 409, body = ErrorEnvelope, description = "`collection_full` (`field: \"hashes\"`): adding them would put more than 10,000 torrents in this collection, or more than 100,000 in all collections together. Nothing is added."),
        (status = 422, body = ErrorEnvelope, description = "`invalid_value`: not 1–500 hashes."),
    )
)]
pub(crate) async fn add_items(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    JsonBody(body): JsonBody<HashList>,
) -> ApiResult<Json<CollectionSummary>> {
    same_origin_json(&headers)?;
    let parsed = hashes(&body)?;
    let adult = s.adult.shown();
    let writer = user_data(&s)?;
    tokio::task::spawn_blocking(move || {
        let mut ids = Vec::new();
        {
            let store = s.reader.lock().expect("reader lock");
            if store.collection(id).map_err(internal)?.is_none() {
                return Err(collection_not_found());
            }
            for h in &parsed {
                // The drawer opens torrents a filter hid, so they can be
                // collected; Adult while hidden is the same 404.
                let (row, _) = visible(&store, h, true, adult).map_err(|e| e.field("hashes"))?;
                if !ids.contains(&row.id) {
                    ids.push(row.id);
                }
            }
        }
        let mut store = writer.lock().expect("user data lock");
        store
            .add_to_collection(id, &ids, unix_now())
            .map_err(|e| store_error(e, "hashes"))?;
        summary_of(&store, id, false, adult).map(Json)
    })
    .await
    .map_err(internal)?
}

/// Takes torrents out of a collection. A hash that isn't in it, is
/// unknown or isn't shown is skipped, so nothing about a withheld
/// torrent is revealed.
#[utoipa::path(
    operation_id = "removeFromCollection",
    post,
    path = "/collections/{id}/items/remove",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id.")),
    request_body = HashList,
    responses(
        (status = 200, body = CollectionSummary),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`."),
        (status = 422, body = ErrorEnvelope, description = "`invalid_value`: not 1–500 hashes."),
    )
)]
pub(crate) async fn remove_items(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    JsonBody(body): JsonBody<HashList>,
) -> ApiResult<Json<CollectionSummary>> {
    same_origin_json(&headers)?;
    let parsed = hashes(&body)?;
    let adult = s.adult.shown();
    let writer = user_data(&s)?;
    tokio::task::spawn_blocking(move || {
        let mut store = writer.lock().expect("user data lock");
        if store.collection(id).map_err(internal)?.is_none() {
            return Err(collection_not_found());
        }
        let mut ids = Vec::new();
        for h in &parsed {
            if let Some(torrent) = store.find(h).map_err(internal)?
                && shown_row(&store, torrent, true, adult)?.is_some()
            {
                ids.push(torrent);
            }
        }
        store
            .remove_from_collection(id, &ids, unix_now())
            .map_err(|e| store_error(e, "hashes"))?;
        summary_of(&store, id, false, adult).map(Json)
    })
    .await
    .map_err(internal)?
}

/// Puts a collection's entries in the order given. The list must name
/// every entry shown by default once (it may also name ones a filter rule
/// hid), with no cap, and may be empty only when none is shown;
/// `409 stale_order` otherwise, so a reorder from an old page can't
/// drop or duplicate entries. Entries not shown to the client (Adult while
/// hidden, and filter-hidden ones it did not name) keep their slots.
#[utoipa::path(
    operation_id = "reorderCollection",
    put,
    path = "/collections/{id}/order",
    tag = "library",
    params(("id" = i64, Path, description = "The collection's id.")),
    request_body = HashList,
    responses(
        (status = 200, body = CollectionSummary),
        (status = 404, body = ErrorEnvelope, description = "`collection_not_found`."),
        (status = 409, body = ErrorEnvelope, description = "`stale_order`: the list isn't exactly the entries."),
        (status = 422, body = ErrorEnvelope, description = "`invalid_value`: not 1–500 hashes."),
    )
)]
pub(crate) async fn reorder(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    JsonBody(body): JsonBody<HashList>,
) -> ApiResult<Json<CollectionSummary>> {
    same_origin_json(&headers)?;
    let parsed = parse_all(&body)?;
    let adult = s.adult.shown();
    let writer = user_data(&s)?;
    tokio::task::spawn_blocking(move || {
        let mut store = writer.lock().expect("user data lock");
        if store.collection(id).map_err(internal)?.is_none() {
            return Err(collection_not_found());
        }
        let current: Vec<i64> = all_entries(&store, id)?
            .into_iter()
            .map(|i| i.torrent_id)
            .collect();
        let required = shown_ids(&store, id, false, adult)?;
        let allowed = shown_ids(&store, id, true, adult)?;
        let stale = || {
            ApiError::new(
                StatusCode::CONFLICT,
                "stale_order",
                "The collection changed; reload it and try again.",
            )
            .field("hashes")
        };
        // More names than entries can't be right; no lookups for it.
        if parsed.len() > current.len() {
            return Err(stale());
        }
        let mut given = Vec::new();
        for h in &parsed {
            let t = store.find(h).map_err(internal)?.ok_or_else(stale)?;
            given.push(t);
        }
        let named: HashSet<i64> = given.iter().copied().collect();
        if named.len() != given.len() || !named.is_subset(&allowed) || !required.is_subset(&named) {
            return Err(stale());
        }
        // The named entries take the named entries' slots, in the order
        // given; every other entry keeps its own.
        let mut next = given.into_iter();
        let full: Vec<i64> = current
            .iter()
            .map(|t| {
                if named.contains(t) {
                    next.next().expect("as many names as slots")
                } else {
                    *t
                }
            })
            .collect();
        store
            .reorder_collection(id, &full, unix_now())
            .map_err(|e| match e {
                StoreError::Invalid(_) => stale(),
                e => store_error(e, "hashes"),
            })?;
        summary_of(&store, id, false, adult).map(Json)
    })
    .await
    .map_err(internal)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_lists_are_bounded_and_named() {
        let list = |hashes: Vec<String>| HashList { hashes };
        let e = hashes(&list(vec![])).unwrap_err();
        assert_eq!(e.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(e.body()["error"]["field"], "hashes");
        assert!(hashes(&list(vec!["ab".repeat(20); MAX_HASHES + 1])).is_err());
        assert_eq!(
            hashes(&list(vec!["AB".repeat(20); MAX_HASHES]))
                .unwrap()
                .len(),
            MAX_HASHES
        );
        let e = hashes(&list(vec!["nope".into()])).unwrap_err();
        assert_eq!(e.code(), "bad_hash");
        assert_eq!(e.body()["error"]["field"], "hashes");
    }

    /// The store's SQL rule for shown entries against the API's per-row
    /// one ([`shown_row`]), over every mix of what either reads: filter
    /// hidden, waiting to be judged, classified Adult or another type,
    /// classified at all, and private.
    #[test]
    fn the_store_shows_exactly_the_rows_shown_row_does() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_store::{Enriched, NewTorrent, StoreConfig, flags};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("dht", "1", 0).unwrap();
        let raws: Vec<Vec<u8>> = (0..32u8)
            .map(|i| {
                let d = |e: Vec<(&str, OwnedValue)>| {
                    OwnedValue::Dict(
                        e.into_iter()
                            .map(|(k, v)| (k.as_bytes().to_vec(), v))
                            .collect(),
                    )
                };
                to_vec(&d(vec![
                    ("length", OwnedValue::Int(1 << 20)),
                    ("name", OwnedValue::Bytes(format!("t{i}").into_bytes())),
                    ("piece length", OwnedValue::Int(1 << 16)),
                    ("pieces", OwnedValue::Bytes(vec![i; 20])),
                ]))
            })
            .collect();
        let infos: Vec<_> = raws
            .iter()
            .map(|r| lodestar_metainfo::Info::parse(r).unwrap())
            .collect();
        let bits = |b: usize| {
            let mut f = 0;
            if b & 1 != 0 {
                f |= flags::HIDDEN;
            }
            if b & 2 != 0 {
                f |= flags::UNSERVED;
            }
            if b & 16 != 0 {
                f |= flags::PRIVATE;
            }
            f
        };
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .enumerate()
            .map(|(b, info)| NewTorrent {
                info,
                raw_info: None,
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: bits(b),
                source: src,
            })
            .collect();
        let ids: Vec<i64> = store
            .insert(&batch)
            .unwrap()
            .into_iter()
            .map(|i| i.id())
            .collect();
        // Bit 8: classified (a parsed row); bit 4: as Adult, else as a
        // film.
        let enriched: Vec<(i64, Enriched)> = ids
            .iter()
            .enumerate()
            .filter(|(b, _)| b & 8 != 0)
            .map(|(b, &id)| {
                let ty = if b & 4 != 0 {
                    ContentType::Adult
                } else {
                    ContentType::Movie
                };
                (
                    id,
                    Enriched {
                        version: 1,
                        content_type: ty.code(),
                        junk_score: 0,
                        comp: Vec::new(),
                        data: Vec::new(),
                    },
                )
            })
            .collect();
        store.set_enrichments(&enriched).unwrap();
        let id = store.create_collection("all", None, 0).unwrap();
        let order: Vec<i64> = ids.iter().rev().copied().collect();
        store.add_to_collection(id, &order, 0).unwrap();
        for hidden in [false, true] {
            for adult in [false, true] {
                let want: Vec<i64> = order
                    .iter()
                    .copied()
                    .filter(|&t| shown_row(&store, t, hidden, adult).unwrap().is_some())
                    .collect();
                assert!(!want.is_empty() && want.len() < order.len());
                let got: Vec<i64> = store
                    .collection_shown_items(id, 0, 100, hidden, hidden_type(adult))
                    .unwrap()
                    .iter()
                    .map(|i| i.torrent_id)
                    .collect();
                assert_eq!(got, want, "hidden {hidden}, adult {adult}");
                let summary = summary_of(&store, id, hidden, adult).unwrap();
                assert_eq!(summary.items, want.len() as u64);
            }
        }
    }

    #[test]
    fn store_errors_map_to_their_answers() {
        assert_eq!(
            store_error(StoreError::NotFound("collection"), "name").code(),
            "collection_not_found"
        );
        let e = store_error(StoreError::NotFound("torrent"), "name");
        assert_eq!(e.code(), "torrent_not_found");
        assert_eq!(e.body()["error"]["field"], "hashes");
        assert_eq!(
            store_error(StoreError::Full("collections"), "name").code(),
            "too_many_collections"
        );
        for cap in ["collection entries", "entries in all collections"] {
            let e = store_error(StoreError::Full(cap), "name");
            assert_eq!(
                (e.status(), e.code()),
                (StatusCode::CONFLICT, "collection_full")
            );
            assert_eq!(e.body()["error"]["field"], "hashes");
        }
    }
}
