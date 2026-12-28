//! Home Assistant's own links taken out of the frontend.
//!
//! The upstream frontend links to Home Assistant's website for help ("Learn more", the `?`
//! buttons), to Nabu Casa's cloud, to HA's forums and companion-app pages, and loads pictures
//! from HA's servers. On enbygg those explain someone else's product. When the frontend is
//! loaded, its JavaScript is rewritten in memory so that every such link goes to enbygg's own
//! guide at `/docs` (help paths are mapped to the matching page by `enbygg_docs::for_ha`) and
//! every picture comes from this server.
//!
//! The only HA addresses left are [`KEPT`]: they are not links but the ids the phone apps log
//! in with, and the login page needs them to recognise the apps.

/// Host prefixes and where they go now. Longer ones first, so `https://home-assistant.io/iOS`
/// is seen before `https://home-assistant.io`.
const REWRITES: &[(&str, &str)] = &[
    (
        "https://brands.home-assistant.io/_/",
        "/api/brands/integration/",
    ),
    ("https://brands.home-assistant.io/", "/api/brands/"),
    ("https://demo.home-assistant.io/stub_config/", "/docs/stub/"),
    ("https://my.home-assistant.io", "/docs/ha/my"),
    ("https://companion.home-assistant.io", "/docs/ha/companion"),
    ("https://community.home-assistant.io", "/docs/ha/community"),
    (
        "https://contributors.home-assistant.io",
        "/docs/ha/contributors",
    ),
    (
        "https://developers.home-assistant.io",
        "/docs/ha/contributors",
    ),
    ("https://rc.home-assistant.io", "/docs/ha"),
    ("https://next.home-assistant.io", "/docs/ha"),
    ("https://www.home-assistant.io", "/docs/ha"),
    ("https://home-assistant.io", "/docs/ha"),
    ("https://account.nabucasa.com", "/docs/ha/nabucasa"),
    ("https://support.nabucasa.com", "/docs/ha/nabucasa"),
    ("https://www.nabucasa.com", "/docs/ha/nabucasa"),
    ("https://newsletter.openhomefoundation.org", "/docs/ha/ohf"),
    ("https://www.openhomefoundation.org", "/docs/ha/ohf"),
];

/// Client ids of the Home Assistant phone apps: kept, so the login page and the token list
/// still recognise them.
pub const KEPT: &[&str] = &[
    "https://home-assistant.io/iOS",
    "https://home-assistant.io/android",
];

/// Hosts that must not be left in the frontend.
const HOSTS: &[&str] = &[
    "home-assistant.io",
    "nabucasa.com",
    "openhomefoundation.org",
];

/// `js` with HA's links rewritten and the About page's branding replaced, or `None` if there
/// was nothing to change.
pub fn clean(js: &str) -> Option<String> {
    let rebranded = about_page(js);
    let js_now = rebranded.as_deref().unwrap_or(js);
    if !HOSTS.iter().any(|h| js_now.contains(h)) {
        return rebranded;
    }
    let mut out = docs_helper(js_now);
    for (from, to) in REWRITES {
        if !out.contains(from) {
            continue;
        }
        // Rewrite each occurrence unless it starts one of the kept app ids.
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(from) {
            next.push_str(&rest[..i]);
            let here = &rest[i..];
            if KEPT
                .iter()
                .any(|k| here.starts_with(k) && !continues_path(&here[k.len()..]))
            {
                next.push_str(from);
            } else {
                next.push_str(to);
            }
            rest = &here[from.len()..];
        }
        next.push_str(rest);
        out = next;
    }
    (out != js).then_some(out)
}

/// The About page (Settings → About) shows Home Assistant's name and logo, and a card saying it
/// is "proud part of" the Open Home Foundation. On enbygg it shows enbygg's, without that card.
fn about_page(js: &str) -> Option<String> {
    const LOGO: &str = "<ha-logo-svg title=";
    const END: &str = "</ha-logo-svg>";
    const CARD: &str = "<ha-card outlined class=\"ohf";
    if !js.contains(LOGO) && !js.contains(CARD) {
        return None;
    }
    let mut out = js.replace("<p>Home Assistant</p>", "<p>enbygg</p>");
    while let Some(i) = out.find(LOGO) {
        let Some(e) = out[i..].find(END) else { break };
        out.replace_range(
            i..i + e + END.len(),
            "<img src=\"/static/icons/enbygg.svg\" alt=\"enbygg\" style=\"width:96px;height:96px\">",
        );
    }
    while let Some(i) = out.find(CARD) {
        let Some(e) = out[i..].find("</ha-card>") else {
            break;
        };
        out.replace_range(i..i + e + "</ha-card>".len(), "");
    }
    (out != js).then_some(out)
}

/// Whether text after a kept id makes it a longer path (`/iOSapp`), not the id itself.
fn continues_path(after: &str) -> bool {
    after
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_')
}

/// The frontend builds help links with one function, copied into many chunks:
///
/// ```js
/// const a="home-assistant.io",o=`https://www.${a}`,s=(e,t)=>`https://${…"rc"…"next":"www"}.${a}${t}`
/// ```
///
/// Both the base (`o`) and the function (`s`) are made to give `/docs/ha…` instead.
fn docs_helper(js: &str) -> String {
    const MARK: &str = "=\"home-assistant.io\",";
    let mut out = String::with_capacity(js.len());
    let mut rest = js;
    while let Some(i) = rest.find(MARK) {
        let name_start = rest[..i]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .map_or(0, |p| p + 1);
        let var = &rest[name_start..i];
        let after = &rest[i + MARK.len()..];
        out.push_str(&rest[..i + MARK.len()]);
        rest = after;
        if var.is_empty() {
            continue;
        }
        let base = format!("`https://www.${{{var}}}`");
        if let Some(b) = rest.find(&base).filter(|b| *b < 40) {
            out.push_str(&rest[..b]);
            out.push_str("\"/docs/ha\"");
            rest = &rest[b + base.len()..];
        }
        // The function: `(e,t)=>`https://${…}.${a}${t}``.
        let host_part = format!("}}.${{{var}}}${{");
        if let (Some(start), Some(h)) = (rest.find("`https://${"), rest.find(&host_part))
            && start < 60
            && h > start
            && h < start + 120
        {
            let arg_end = rest[h + host_part.len()..].find("}`");
            if let Some(e) = arg_end {
                let arg = &rest[h + host_part.len()..h + host_part.len() + e];
                out.push_str(&rest[..start]);
                out.push_str(&format!("`/docs/ha${{{arg}}}`"));
                rest = &rest[h + host_part.len() + e + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// HA addresses still in `js` that aren't [`KEPT`]: none, once [`clean`] has run.
pub fn leftovers(js: &str) -> Vec<String> {
    let mut found = Vec::new();
    for scheme in ["https://", "http://"] {
        let mut rest = js;
        while let Some(i) = rest.find(scheme) {
            let here = &rest[i..];
            let end = here
                .find(['"', '\'', '`', ' ', ')', '<', '>', '\\'])
                .unwrap_or(here.len());
            let url = &here[..end];
            let host = url[scheme.len()..]
                .split(['/', '?', '#', '$'])
                .next()
                .unwrap_or("");
            if HOSTS
                .iter()
                .any(|h| host == *h || host.ends_with(&format!(".{h}")))
                && !KEPT.contains(&url)
            {
                found.push(url.to_string());
            }
            rest = &here[scheme.len()..];
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_help_link_function_points_at_enbyggs_guide() {
        let js = r#"34529(e,t,i){i(19945);const a="home-assistant.io",o=`https://www.${a}`,s=(e,t)=>`https://${e.includes("b")?"rc":e.includes("dev")?"next":"www"}.${a}${t}`;i.d(t,{},{Gb:"/docs/x",RD:o,je:s})}"#;
        let out = clean(js).unwrap();
        assert!(
            out.contains(r#"const a="home-assistant.io",o="/docs/ha",s=(e,t)=>`/docs/ha${t}`;"#),
            "{out}"
        );
        assert!(leftovers(&out).is_empty());
    }

    #[test]
    fn links_go_to_the_guide_and_pictures_come_from_this_server() {
        let js = r#"href="https://www.nabucasa.com" a="https://my.home-assistant.io/create-link/?x" b=`https://brands.home-assistant.io/_/cloud/${d}icon.png` c="https://demo.home-assistant.io/stub_config/kitchen.png" d="https://www.home-assistant.io/docs/authentication/" e="https://home-assistant.io/android""#;
        let out = clean(js).unwrap();
        assert!(out.contains(r#"href="/docs/ha/nabucasa""#));
        assert!(out.contains(r#"a="/docs/ha/my/create-link/?x""#));
        assert!(out.contains("b=`/api/brands/integration/cloud/${d}icon.png`"));
        assert!(out.contains(r#"c="/docs/stub/kitchen.png""#));
        assert!(out.contains(r#"d="/docs/ha/docs/authentication/""#));
        // The app's client id stays, and is not counted as left over.
        assert!(out.contains(r#"e="https://home-assistant.io/android""#));
        assert!(leftovers(&out).is_empty(), "{:?}", leftovers(&out));
    }

    #[test]
    fn the_about_page_shows_enbygg() {
        let js = r#"<ha-card outlined class="header"> <a href=${x}> <ha-logo-svg title=${this.hass.localize("ui.panel.config.info.home_assistant_logo")}> </ha-logo-svg> </a> <p>Home Assistant</p> </ha-card> <ha-card outlined class="ohf ${t?"dark":""}"> <div> ${l("proud_part_of")} </div> <a href="https://www.openhomefoundation.org"> <img src="/static/icons/ohf.svg"/> </a> </ha-card> <ha-card outlined class="pages">"#;
        let out = clean(js).unwrap();
        assert!(
            out.contains(r#"<img src="/static/icons/enbygg.svg""#),
            "{out}"
        );
        assert!(out.contains("<p>enbygg</p>"));
        assert!(
            !out.contains("ohf") && !out.contains("proud_part_of"),
            "{out}"
        );
        assert!(out.contains(r#"<ha-card outlined class="pages">"#));
        // The cloud page's logo (no title) is left alone.
        assert_eq!(clean("<ha-logo-svg></ha-logo-svg>"), None);
    }

    #[test]
    fn host_checks_and_other_text_are_left_alone() {
        assert_eq!(clean(r#"t.endsWith(".github.com")||x"#), None);
        let js = r#""home-assistant.io"===t||t.endsWith(".home-assistant.io")"#;
        assert_eq!(clean(js), None);
    }

    /// The real frontend, when it has been fetched (`scripts/fetch-frontend.sh`): nothing of
    /// HA's is left after cleaning.
    #[test]
    fn the_fetched_frontend_has_no_home_assistant_links_left() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/frontend/hass_frontend");
        let mut checked = 0;
        for dir in ["frontend_latest", "frontend_es5"] {
            let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("js") {
                    continue;
                }
                let js = std::fs::read_to_string(&p).unwrap();
                let out = clean(&js).unwrap_or(js);
                let left = leftovers(&out);
                assert!(left.is_empty(), "{}: {left:?}", p.display());
                checked += 1;
            }
        }
        eprintln!("checked {checked} frontend files");
    }
}
