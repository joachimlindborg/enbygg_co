//! `/docs`: enbygg's guide (from `enbygg-docs`), and the addresses the cleaned frontend uses in
//! place of Home Assistant's (see [`crate::clean`]).
//!
//! - `/docs/…`: the guide's pages and pictures.
//! - `/docs/ha/…`: a Home Assistant help path, sent on to the matching page of the guide.
//! - `/docs/stub/…`: sample pictures for new picture cards (HA loads them from its demo site).
//! - `/api/brands/…`: integration logos. Every one is enbygg's mark for now; HA loads them from
//!   its own servers.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, Query};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use enbygg_docs::Found;

use crate::AppState;

const MARK: &[u8] = include_bytes!("../brand/logo.svg");

/// A plain picture for picture cards until the user picks their own.
const STUB: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 225"><rect width="400" height="225" fill="#fbe2d3"/><path d="M0 225 120 110l70 60 60-45 150 100z" fill="#f09a6f"/><circle cx="310" cy="60" r="26" fill="#B7410E"/></svg>"##;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/docs", get(|| async { Redirect::permanent("/docs/") }))
        .route("/docs/", get(|| async { page("guide/", None) }))
        .route(
            "/docs/ha",
            get(|| async { Redirect::to(&enbygg_docs::for_ha("")) }),
        )
        .route("/docs/ha/{*path}", get(ha))
        .route("/docs/stub/{*name}", get(stub))
        .route("/docs/{*path}", get(doc))
        .route("/api/brands/{*path}", get(brand))
}

fn page(path: &str, note: Option<&str>) -> Response {
    match enbygg_docs::find(path, note) {
        Found::Page(html) => Html(html).into_response(),
        Found::File(bytes, ct) => (
            [
                (header::CONTENT_TYPE, ct),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            bytes,
        )
            .into_response(),
        Found::Moved(to) => Redirect::permanent(&to).into_response(),
        Found::NotFound => match enbygg_docs::find(
            "guide/",
            Some(&format!(
                "There is no page at /docs/{path}. Here is the start of the guide."
            )),
        ) {
            Found::Page(html) => (StatusCode::NOT_FOUND, Html(html)).into_response(),
            _ => (StatusCode::NOT_FOUND, "404: Not Found").into_response(),
        },
    }
}

async fn doc(Path(path): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    let note = q.get("from").map(|from| {
        format!(
            "You followed a help link about “{from}”, a Home Assistant feature that enbygg \
             doesn't have. Below is what enbygg leaves out, and what to use instead."
        )
    });
    page(&path, note.as_deref())
}

/// A Home Assistant help path: on to the guide's page for it.
async fn ha(Path(path): Path<String>) -> Redirect {
    let to = enbygg_docs::for_ha(&path);
    if to.starts_with("/docs/guide/not-in-enbygg") {
        let from: String = path
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
            .take(120)
            .collect();
        return Redirect::to(&format!("{to}?from=/{from}"));
    }
    Redirect::to(&to)
}

async fn stub(Path(_name): Path<String>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        STUB,
    )
        .into_response()
}

async fn brand(Path(_path): Path<String>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MARK,
    )
        .into_response()
}
