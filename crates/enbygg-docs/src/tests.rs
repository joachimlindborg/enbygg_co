#![allow(clippy::unwrap_used)]

use super::*;

/// Relative links in a page, as written: (target, anchor).
fn links(markdown: &str) -> Vec<String> {
    let (_, body) = split_front_matter(markdown);
    let mut out = Vec::new();
    for ev in Parser::new_ext(body, Options::ENABLE_TABLES) {
        if let Event::Start(Tag::Link { dest_url, .. })
        | Event::Start(Tag::Image { dest_url, .. }) = ev
        {
            out.push(dest_url.to_string());
        }
    }
    out
}

fn headings(markdown: &str) -> Vec<String> {
    let (_, body) = split_front_matter(markdown);
    let mut out = Vec::new();
    let mut text: Option<String> = None;
    for ev in Parser::new_ext(body, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(Tag::Heading { .. }) => text = Some(String::new()),
            Event::End(TagEnd::Heading(_)) => out.extend(text.take().map(|t| slug(&t))),
            Event::Text(t) | Event::Code(t) => {
                if let Some(s) = &mut text {
                    s.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
}

fn md(key: &str) -> String {
    String::from_utf8_lossy(file(&format!("{key}.md")).unwrap()).into_owned()
}

#[test]
fn every_page_in_the_guide_is_listed_and_every_listed_page_exists() {
    let listed: Vec<&str> = NAV
        .iter()
        .flat_map(|(_, p)| p.iter().map(|(_, k)| *k))
        .collect();
    for k in &listed {
        assert!(
            file(&format!("{k}.md")).is_some(),
            "{k} is listed but missing"
        );
    }
    for p in pages().filter(|p| p.starts_with("guide/")) {
        assert!(listed.contains(&p), "{p} is not in NAV");
    }
}

/// The page (path under `docs/`, without `.md`) a `/docs/…` address serves, and its anchor.
fn served(addr: &str) -> (String, Option<String>) {
    let path = addr.trim_start_matches("/docs/");
    let (page, anchor) = match path.split_once('#') {
        Some((p, a)) => (p, Some(a.to_string())),
        None => (path, None),
    };
    let page = page.split('?').next().unwrap_or_default();
    let key = match page.strip_suffix('/') {
        Some("") => "index".to_string(),
        Some(dir) => format!("{dir}/index"),
        None if page.is_empty() => "index".to_string(),
        None => page.to_string(),
    };
    (key, anchor)
}

#[test]
fn links_between_pages_lead_somewhere() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut bad = Vec::new();
    for key in pages() {
        let text = md(key);
        for target in links(&text) {
            let to = link(key, &target);
            if let Some(path) = to.strip_prefix(REPO) {
                let path = path
                    .trim_start_matches('/')
                    .split('#')
                    .next()
                    .unwrap_or_default();
                if !repo.join(path).exists() {
                    bad.push(format!("{key}: {target} (no {path} in the repository)"));
                }
                continue;
            }
            if !to.starts_with("/docs/") {
                continue;
            }
            let (page, anchor) = served(&to);
            if page.ends_with(".svg") {
                if file(&page).is_none() {
                    bad.push(format!("{key}: {target} (no {page})"));
                }
                continue;
            }
            if file(&format!("{page}.md")).is_none() {
                bad.push(format!("{key}: {target} (no {page}.md)"));
                continue;
            }
            if let Some(a) = anchor
                && !headings(&md(&page)).contains(&a)
            {
                bad.push(format!("{key}: {target} (no heading #{a} in {page})"));
            }
        }
    }
    assert!(bad.is_empty(), "broken links:\n{}", bad.join("\n"));
}

#[test]
fn links_are_served_where_github_would_show_them() {
    assert_eq!(
        link("guide/install", "configuration.md"),
        "/docs/guide/configuration"
    );
    assert_eq!(
        link("guide/install", "plugins/index.md"),
        "/docs/guide/plugins/"
    );
    assert_eq!(
        link("guide/plugins/hue", "../energy.md#x"),
        "/docs/guide/energy#x"
    );
    assert_eq!(
        link("guide/plugins/index", "../../plc-nodes.md"),
        "/docs/plc-nodes"
    );
    assert_eq!(link("index", "guide/index.md"), "/docs/guide/");
    assert_eq!(
        link("plc-nodes", "../crates/enbygg-modbus/profiles"),
        format!("{REPO}/crates/enbygg-modbus/profiles")
    );
    assert_eq!(link("guide/x", "https://ntfy.sh"), "https://ntfy.sh");
    assert_eq!(link("guide/x", "#here"), "#here");
}

#[test]
fn home_assistant_help_links_go_to_pages_that_exist() {
    for ha in [
        "/docs/automation/trigger/",
        "/docs/configuration/securing/#remote-access",
        "/integrations/hue/",
        "/integrations/zha/",
        "/integrations/dsmr",
        "/voice_control/",
        "/docs/energy/electricity-grid/",
        "/getting-started/onboarding/",
        "/docs/locked_out/#forgot-password",
        "nabucasa/account",
        "",
    ] {
        let to = for_ha(ha);
        let (key, anchor) = served(&to);
        assert!(file(&format!("{key}.md")).is_some(), "{ha} → {to}");
        if let Some(a) = anchor {
            assert!(headings(&md(&key)).contains(&a), "{ha} → {to}");
        }
    }
    assert_eq!(for_ha("/integrations/hue/"), "/docs/guide/plugins/hue");
    assert_eq!(
        for_ha("/contributors/core/entities/sensor/"),
        "/docs/guide/history"
    );
    assert_eq!(
        for_ha("/integrations/zha/"),
        "/docs/guide/plugins/zigbee2mqtt"
    );
    assert_eq!(for_ha("/integrations/sonos/"), "/docs/guide/plugins/index");
    assert_eq!(for_ha("/voice_control/"), "/docs/guide/not-in-enbygg");
    assert_eq!(for_ha(""), "/docs/guide/");
    assert_eq!(for_ha("/issues"), "/docs/guide/help");
    // Templates are left out on purpose: the page that says so, not the config file's.
    for t in ["/docs/configuration/templating/", "/docs/templating/"] {
        assert_eq!(
            for_ha(t),
            "/docs/guide/not-in-enbygg#left-out-on-purpose",
            "{t}"
        );
    }
    assert_eq!(for_ha("/developers/credits/"), "/docs/guide/help");
    assert_eq!(for_ha("/developers/docs/"), "/docs/writing-plugins");
}

#[test]
fn links_out_of_the_guide_open_in_a_new_tab() {
    let page = render(
        "guide/index",
        "# T\n\nSee [the firmware](../../firmware/plc-node/README.md), \
         [ntfy](https://ntfy.sh) and [History](history.md).\n",
        None,
    );
    // Outside links (GitHub refuses to be framed) open in a new tab; the guide's own don't.
    assert!(
        page.contains("href=\"https://ntfy.sh\" target=\"_blank\" rel=\"noopener\">ntfy</a>"),
        "{page}"
    );
    assert!(
        page.contains("target=\"_blank\" rel=\"noopener\">the firmware</a>"),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/docs/guide/history\">History</a>"),
        "{page}"
    );
    // The home link doesn't try to lead the page away from inside the panel's frame.
    assert!(!page.contains("_top"), "{page}");
}

#[test]
fn paths_find_their_pages() {
    assert_eq!(find("guide", None), Found::Moved("/docs/guide/".into()));
    assert_eq!(
        find("guide/install.md", None),
        Found::Moved("/docs/guide/install".into())
    );
    assert_eq!(
        find("tutorial.html", None),
        Found::Moved("/docs/tutorial".into())
    );
    assert_eq!(
        find("guide/plugins/index.md", None),
        Found::Moved("/docs/guide/plugins/".into())
    );
    assert_eq!(find("nothing", None), Found::NotFound);
    let Found::Page(html) = find("guide/install", Some("From a help link")) else {
        panic!("no page");
    };
    assert!(
        html.contains("<title>Install and first start · enbygg</title>"),
        "{html}"
    );
    assert!(html.contains("class=\"here\""));
    assert!(html.contains("From a help link"));
    assert!(matches!(
        find("architecture.svg", None),
        Found::File(_, "image/svg+xml")
    ));
}

#[test]
fn nothing_in_the_guide_sends_readers_to_home_assistant_for_help() {
    for key in pages() {
        let text = md(key);
        for target in links(&text) {
            assert!(
                !target.contains("home-assistant.io/docs")
                    && !target.contains("home-assistant.io/integrations"),
                "{key} links to {target}"
            );
        }
    }
}

#[test]
fn headings_get_github_style_ids() {
    assert_eq!(
        slug("Reaching enbygg from outside"),
        "reaching-enbygg-from-outside"
    );
    assert_eq!(slug("`[[plugin]]` sections"), "plugin-sections");
    assert_eq!(slug("P1 / HAN meter"), "p1--han-meter");
}
