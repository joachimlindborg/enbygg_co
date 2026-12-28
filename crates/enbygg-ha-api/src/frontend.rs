//! Serving the official HA frontend from a `hass_frontend` directory (the
//! `home-assistant-frontend` package matching the pinned HA version).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::Digest as _;
use tower_http::services::{ServeDir, ServeFile};

use crate::AppState;

/// The browser's theme colour: enbygg rust.
const THEME_COLOR: &str = crate::brand::RUST;

/// First path segments that load the app (`index.html`): the frontend's built-in panels and
/// the ones enbygg's components register (see [`panels`]).
const PANEL_PATHS: &[&str] = &[
    "lovelace",
    "config",
    "profile",
    "light",
    "security",
    "climate",
    "home",
    "maintenance",
    "history",
    "energy",
    "graphs",
    "plc",
    "heatpump",
    "guide",
    "notfound",
    "_my_redirect",
];

pub struct Frontend {
    root: PathBuf,
    index_html: String,
    authorize_html: String,
    /// Frontend files enbygg changes (Home Assistant's links taken out, the sidebar title),
    /// done the first time each is asked for: `dir/name` → the changed file, or `None` when it
    /// needs no change and is served as it is.
    patched: Mutex<HashMap<String, Option<Patched>>>,
    /// The scripts that exist (`dir/name`), listed at start: only these are looked at and
    /// kept, so asking for made-up names fills no memory.
    scripts: HashSet<String>,
}

/// A changed frontend file: gzipped, with an ETag of its contents.
#[derive(Clone)]
struct Patched {
    gz: axum::body::Bytes,
    etag: String,
}

impl Frontend {
    pub fn load(root: &Path) -> std::io::Result<Self> {
        let template = std::fs::read_to_string(root.join("index.html"))?;
        let authorize = std::fs::read_to_string(root.join("authorize.html"))?;
        Ok(Self {
            root: root.to_path_buf(),
            index_html: crate::brand::rebrand_html(&render_index(&template), false),
            authorize_html: crate::brand::rebrand_html(&authorize, true),
            patched: Mutex::default(),
            scripts: list_scripts(root),
        })
    }

    /// `dir/name` with Home Assistant's links taken out, if it has any; made once, off the
    /// async threads.
    async fn patched(&self, dir: &str, name: &str) -> Option<Patched> {
        let key = format!("{dir}/{name}");
        if !self.scripts.contains(&key) {
            return None;
        }
        if let Some(p) = self.patched.lock().get(&key) {
            return p.clone();
        }
        let path = self.root.join(dir).join(name);
        let p = tokio::task::spawn_blocking(move || patch_file(&path))
            .await
            .ok()
            .flatten();
        self.patched.lock().insert(key, p.clone());
        p
    }
}

/// The `.js` files in `frontend_latest` and `frontend_es5`, as `dir/name`.
fn list_scripts(root: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    for dir in ["frontend_latest", "frontend_es5"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for e in entries.flatten() {
            if let Some(name) = e.file_name().to_str()
                && name.ends_with(".js")
            {
                out.insert(format!("{dir}/{name}"));
            }
        }
    }
    out
}

/// One JavaScript file with Home Assistant's links rewritten ([`crate::clean`]) or its sidebar
/// title changed; `None` if it needs neither (or can't be read).
fn patch_file(path: &Path) -> Option<Patched> {
    let js = std::fs::read_to_string(path).ok()?;
    let cleaned = crate::clean::clean(&js);
    let base = cleaned.as_deref().unwrap_or(&js);
    let text = crate::brand::retitle(base).or(cleaned)?;
    let gz = match gzip(text.as_bytes()) {
        Ok(gz) => gz,
        Err(e) => {
            tracing::warn!("frontend: {}: {e}", path.display());
            return None;
        }
    };
    let mut h = sha2::Sha256::new();
    h.update(text.as_bytes());
    let digest = h.finalize();
    let etag = format!(
        "\"{}\"",
        digest[..12]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    Some(Patched {
        gz: gz.into(),
        etag,
    })
}

fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write as _;
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(bytes)?;
    z.finish()
}

/// A changed file: gzipped as kept, or unpacked for the rare client that can't take gzip. Its
/// ETag lets a browser keep it; the next enbygg version may change it under the same name, so
/// it is checked each time (a 304 when unchanged).
fn patched_response(p: Patched, headers: &axum::http::HeaderMap) -> Response {
    let cache = [
        (header::ETAG, p.etag.clone()),
        (header::CACHE_CONTROL, "no-cache".to_string()),
        (header::VARY, "Accept-Encoding".to_string()),
    ];
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == p.etag))
    {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    let gzip_ok = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("gzip"));
    let js = [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")];
    if gzip_ok {
        return (js, cache, [(header::CONTENT_ENCODING, "gzip")], p.gz).into_response();
    }
    use std::io::Read as _;
    let mut text = Vec::new();
    match flate2::read::GzDecoder::new(&p.gz[..]).read_to_end(&mut text) {
        Ok(_) => (js, cache, text).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A file under `frontend_latest` or `frontend_es5`: changed if it needs to be, else as it is.
async fn asset(fe: Arc<Frontend>, dir: &'static str, req: Request) -> Response {
    let rest = req
        .uri()
        .path()
        .strip_prefix(&format!("/{dir}/"))
        .unwrap_or_default()
        .to_string();
    if rest.ends_with(".js")
        && !rest.contains('/')
        && !rest.contains("..")
        && let Some(p) = fe.patched(dir, &rest).await
    {
        return patched_response(p, req.headers());
    }
    let mut serve = ServeDir::new(fe.root.join(dir))
        .precompressed_br()
        .precompressed_gzip();
    let (mut parts, body) = req.into_parts();
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    parts.uri = match format!("/{rest}{query}").parse() {
        Ok(u) => u,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    match serve.try_call(Request::from_parts(parts, body)).await {
        Ok(r) => r.map(axum::body::Body::new).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Fill in `index.html` as HA does: `theme_color`, and no extra modules. The file has two
/// `{% for %}` loops over the (empty) module lists and one value, so no template engine.
fn render_index(page: &str) -> String {
    let mut out = String::with_capacity(page.len());
    let mut rest = page;
    while let Some(start) = rest.find("{%") {
        let Some(end) = rest[start..]
            .find("endfor")
            .and_then(|e| rest[start + e..].find("%}").map(|c| start + e + c + 2))
        else {
            break;
        };
        // `{%-`/`-%}` trim the whitespace around the loop.
        out.push_str(rest[..start].trim_end());
        rest = rest[end..].trim_start();
    }
    out.push_str(rest);
    out.replace("{{ theme_color }}", THEME_COLOR)
}

/// Routes for the frontend's files and pages. Without a frontend directory, `/` says how to
/// get one.
pub fn routes(frontend: Option<Arc<Frontend>>) -> Router<AppState> {
    let Some(fe) = frontend else {
        return Router::new()
            .route("/", get(no_frontend))
            .merge(crate::docs::routes());
    };
    let root = fe.root.clone();
    let file = |name: &str| {
        ServeFile::new(root.join(name))
            .precompressed_br()
            .precompressed_gzip()
    };
    let dir = |name: &str| {
        ServeDir::new(root.join(name))
            .precompressed_br()
            .precompressed_gzip()
    };
    let authorize = fe.authorize_html.clone();
    let mut router = crate::brand::routes()
        .merge(crate::docs::routes())
        .route(
            "/auth/authorize",
            get(move || {
                let html = authorize.clone();
                async move { Html(html) }
            }),
        )
        .route_service("/onboarding.html", file("onboarding.html"))
        .nest_service("/static", dir("static"))
        .route("/frontend_latest/{*path}", {
            let fe = fe.clone();
            get(move |req: Request| asset(fe.clone(), "frontend_latest", req))
        })
        .route("/frontend_es5/{*path}", {
            let fe = fe.clone();
            get(move |req: Request| asset(fe.clone(), "frontend_es5", req))
        })
        .route("/manifest.json", get(manifest))
        .route("/", get(index))
        .route(
            "/developer-tools",
            get(|| async { Redirect::permanent("/config/developer-tools") }),
        )
        .route(
            "/.well-known/change-password",
            get(|| async { Redirect::to("/profile") }),
        );
    // Home Assistant's service worker keeps the frontend's scripts in its own cache and
    // answers from it, so a browser that ran it would never see enbygg's changed files. This
    // one takes its place: it deletes those caches and leaves every request to the network.
    for name in ["service_worker.js", "sw-modern.js", "sw-legacy.js"] {
        router = router.route(&format!("/{name}"), get(service_worker));
    }
    router = router.route_service("/robots.txt", file("robots.txt"));
    router.fallback(panel)
}

/// The service worker enbygg serves in place of Home Assistant's: no offline cache.
const SERVICE_WORKER: &str = "// enbygg: no offline cache. It replaces a worker an earlier visit \
installed, deletes that worker's caches and leaves every request to the network.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys()
      .then((keys) => Promise.all(keys.map((key) => caches.delete(key))))
      .then(() => self.clients.claim()),
  );
});
";

async fn service_worker() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        SERVICE_WORKER,
    )
        .into_response()
}

async fn no_frontend() -> Html<&'static str> {
    Html(
        "<!DOCTYPE html><title>enbygg</title><h1>enbygg is running</h1>\
         <p>The HA frontend is not installed. Run <code>scripts/fetch-frontend.sh</code> and \
         start enbygg with <code>--frontend .cache/frontend/hass_frontend</code>.</p>\
         <p>The API is at <code>/api/</code> and <code>/api/websocket</code>.</p>",
    )
}

async fn index(State(app): State<AppState>) -> Response {
    match &app.frontend {
        Some(fe) => Html(fe.index_html.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `/{panel}/...` loads the app for known panels; everything else is a 404.
async fn panel(State(app): State<AppState>, req: Request) -> Response {
    let first = req
        .uri()
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    match &app.frontend {
        Some(fe) if *req.method() == axum::http::Method::GET && PANEL_PATHS.contains(&first) => {
            Html(fe.index_html.clone()).into_response()
        }
        _ => (StatusCode::NOT_FOUND, "404: Not Found").into_response(),
    }
}

async fn manifest() -> Response {
    let icons: Vec<Value> = [192, 384, 512, 1024]
        .iter()
        .map(|s| {
            json!({"src": format!("/static/icons/favicon-{s}x{s}.png"), "sizes": format!("{s}x{s}"),
                   "type": "image/png", "purpose": "any"})
        })
        .collect();
    let body = json!({
        "background_color": "#FFFFFF",
        "description": "enbygg: a small, fast home automation core.",
        "dir": "ltr",
        "display": "standalone",
        "icons": icons,
        "id": "/?homescreen=1",
        "lang": "en-US",
        "name": "enbygg",
        "short_name": "enbygg",
        "start_url": "/?homescreen=1",
        "theme_color": THEME_COLOR,
    });
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        body.to_string(),
    )
        .into_response()
}

fn panel_json(
    name: &str,
    icon: Option<&str>,
    title: Option<&str>,
    admin: bool,
    sidebar: bool,
) -> Value {
    json!({
        "component_name": name,
        "icon": icon,
        "title": title,
        "default_visible": true,
        "config": null,
        "url_path": name,
        "require_admin": admin,
        "config_panel_domain": null,
        "show_in_sidebar": sidebar,
    })
}

/// `get_panels`: the panels enbygg backs. History adds HA's history and energy panels, and
/// enbygg's own graphs; a heat pump among the sensors adds its schematic.
pub fn panels(history: bool, rules: bool, heat_pump: bool) -> Value {
    let mut list = vec![
        panel_json("lovelace", None, None, false, true),
        panel_json("config", Some("mdi:cog"), Some("config"), true, true),
        panel_json("profile", None, None, false, true),
        panel_json("notfound", None, None, false, true),
        panel_json("_my_redirect", None, None, false, true),
        panel_json("light", Some("mdi:lamps"), Some("light"), false, false),
        panel_json(
            "security",
            Some("mdi:security"),
            Some("security"),
            false,
            false,
        ),
        panel_json(
            "climate",
            Some("mdi:home-thermometer"),
            Some("climate"),
            false,
            false,
        ),
        panel_json("home", Some("mdi:home"), Some("home"), false, false),
        panel_json(
            "maintenance",
            Some("mdi:wrench"),
            Some("maintenance"),
            false,
            false,
        ),
    ];
    if history {
        list.push(panel_json(
            "history",
            Some("mdi:chart-box"),
            Some("history"),
            false,
            true,
        ));
        list.push(panel_json(
            "energy",
            Some("mdi:lightning-bolt"),
            Some("energy"),
            false,
            true,
        ));
        let mut graphs = panel_json(
            "iframe",
            Some("mdi:chart-areaspline"),
            Some("Graphs"),
            false,
            true,
        );
        graphs["url_path"] = "graphs".into();
        graphs["config"] = json!({"url": "/enbygg/history"});
        list.push(graphs);
    }
    if rules {
        let mut plc = panel_json("iframe", Some("mdi:state-machine"), Some("PLC"), true, true);
        plc["url_path"] = "plc".into();
        plc["config"] = json!({"url": "/enbygg/plc"});
        list.push(plc);
    }
    if heat_pump {
        let mut hp = panel_json(
            "iframe",
            Some("mdi:heat-pump"),
            Some("Heat pump"),
            false,
            true,
        );
        hp["url_path"] = "heatpump".into();
        hp["config"] = json!({"url": "/enbygg/heatpump"});
        list.push(hp);
    }
    // The guide, at the bottom of the sidebar's own pages.
    let mut guide = panel_json(
        "iframe",
        Some("mdi:book-open-variant"),
        Some("Docs"),
        false,
        true,
    );
    guide["url_path"] = "guide".into();
    guide["config"] = json!({"url": "/docs/"});
    list.push(guide);
    let mut m = serde_json::Map::new();
    for p in list {
        if let Some(name) = p["url_path"].as_str() {
            m.insert(name.to_string(), p.clone());
        }
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_ha_index_template() {
        let t = concat!(
            r#"<meta name="theme-color" content="{{ theme_color }}"><script>"#,
            "{%- for extra_module in extra_modules -%}\n",
            "        import(\"{{ extra_module }}\");\n",
            "{%- endfor -%}\n",
            "</script>",
        );
        assert_eq!(
            render_index(t),
            r##"<meta name="theme-color" content="#B7410E"><script></script>"##
        );
    }

    #[test]
    fn panel_list() {
        let p = panels(true, true, false);
        assert_eq!(p["plc"]["config"]["url"], "/enbygg/plc");
        assert_eq!(p["plc"]["require_admin"], true);
        assert!(panels(true, false, false).get("plc").is_none());
        assert_eq!(p["graphs"]["config"]["url"], "/enbygg/history");
        assert_eq!(p["guide"]["config"]["url"], "/docs/");
        assert!(panels(false, false, false).get("history").is_none());
        assert!(p.get("heatpump").is_none());
        assert_eq!(
            panels(false, false, true)["heatpump"]["config"]["url"],
            "/enbygg/heatpump"
        );
        assert_eq!(p["config"]["require_admin"], true);
        assert_eq!(p["lovelace"]["show_in_sidebar"], true);
    }

    #[test]
    fn a_changed_file_is_kept_by_the_browser_until_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.js");
        std::fs::write(&path, r#"a="https://www.home-assistant.io/docs/energy/";"#).unwrap();
        let p = patch_file(&path).unwrap();
        // Files without Home Assistant's links are served as they are.
        std::fs::write(dir.path().join("y.js"), "let a = 1;").unwrap();
        assert!(patch_file(&dir.path().join("y.js")).is_none());

        let mut h = axum::http::HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, "gzip".parse().unwrap());
        let r = patched_response(p.clone(), &h);
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::ETAG], p.etag.as_str());
        assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip");
        h.insert(header::IF_NONE_MATCH, p.etag.parse().unwrap());
        let r = patched_response(p, &h);
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn only_scripts_that_exist_are_looked_at_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html></html>").unwrap();
        std::fs::write(dir.path().join("authorize.html"), "<html></html>").unwrap();
        std::fs::create_dir(dir.path().join("frontend_latest")).unwrap();
        std::fs::write(
            dir.path().join("frontend_latest/a.js"),
            r#"a="https://www.home-assistant.io/docs/energy/";"#,
        )
        .unwrap();
        let fe = Frontend::load(dir.path()).unwrap();
        assert!(fe.patched("frontend_latest", "a.js").await.is_some());
        // Made-up names: nothing read, nothing kept.
        for i in 0..100 {
            let name = format!("made-up-{i}.js");
            assert!(fe.patched("frontend_latest", &name).await.is_none());
        }
        assert_eq!(fe.patched.lock().len(), 1);
    }

    #[tokio::test]
    async fn the_service_worker_clears_old_caches_and_keeps_none() {
        let r = service_worker().await;
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache");
        let body = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        let js = String::from_utf8(body.to_vec()).unwrap();
        assert!(js.contains("caches.delete"));
        assert!(!js.contains("fetch"), "{js}");
    }
}
