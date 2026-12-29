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
        // The address isn't repeated in the note, so a link can't put words in the guide.
        Found::NotFound => match enbygg_docs::find(
            "guide/",
            Some("There is no page at that address. Here is the start of the guide."),
        ) {
            Found::Page(html) => (StatusCode::NOT_FOUND, Html(html)).into_response(),
            _ => (StatusCode::NOT_FOUND, "404: Not Found").into_response(),
        },
    }
}

async fn doc(Path(path): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    // Only the page help links land on gets the note, and only with a path in it: a link
    // can't put other words in the guide.
    let note = q
        .get("from")
        .filter(|_| path.trim_end_matches(".html") == "guide/not-in-enbygg")
        .map(|from| help_path(from))
        .filter(|from| !from.is_empty())
        .map(|from| {
            format!(
                "You followed a help link about “/{from}”, a Home Assistant feature that \
                 enbygg doesn't have. Below is what enbygg leaves out, and what to use instead."
            )
        });
    page(&path, note.as_deref())
}

/// A help path as the note shows it: letters, digits and `/-_.`, at most 120 of them.
fn help_path(path: &str) -> String {
    path.trim_start_matches('/')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
        .take(120)
        .collect()
}

/// A Home Assistant help path: on to the guide's page for it.
async fn ha(Path(path): Path<String>) -> Response {
    // Pictures from Home Assistant's site (a new picture header's sample image): a sample here.
    if path.trim_start_matches('/').starts_with("images/") {
        return stub(Path(path)).await;
    }
    let to = enbygg_docs::for_ha(&path);
    if to.starts_with("/docs/guide/not-in-enbygg") {
        let from = help_path(&path);
        return Redirect::to(&format!("{to}?from=/{from}")).into_response();
    }
    Redirect::to(&to).into_response()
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    async fn text(r: Response) -> String {
        let b = axum::body::to_bytes(r.into_body(), 1 << 22).await.unwrap();
        String::from_utf8_lossy(&b).into_owned()
    }

    fn from(v: &str) -> Query<HashMap<String, String>> {
        Query(HashMap::from([("from".to_string(), v.to_string())]))
    }

    #[tokio::test]
    async fn only_the_not_in_enbygg_page_shows_a_help_path() {
        let r = doc(Path("guide/not-in-enbygg".into()), from("/voice_control/")).await;
        assert!(text(r).await.contains("about “/voice_control/”"));
        // Another page: no note at all.
        let r = doc(Path("guide/users".into()), from("/x")).await;
        assert!(!text(r).await.contains("You followed a help link"));
        // Words other than a path are dropped.
        let r = doc(
            Path("guide/not-in-enbygg".into()),
            from("your password was reset, log in at evil.example"),
        )
        .await;
        let t = text(r).await;
        assert!(!t.contains("password was reset"), "{t}");
        assert!(!t.contains(" log in at"), "{t}");
    }

    #[tokio::test]
    async fn a_missing_page_doesnt_repeat_the_address() {
        let r = doc(
            Path("Your account is locked, call 555-0100".into()),
            Query(HashMap::new()),
        )
        .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let t = text(r).await;
        assert!(t.contains("There is no page at that address"), "{t}");
        assert!(!t.contains("locked"), "{t}");
        assert!(!t.contains("555"), "{t}");
    }

    #[tokio::test]
    async fn pictures_from_home_assistants_site_are_samples() {
        let r = ha(Path(
            "images/lovelace/header-footer/balloons-header.png".into(),
        ))
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "image/svg+xml");
        let r = ha(Path("voice_control/".into())).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }
}
