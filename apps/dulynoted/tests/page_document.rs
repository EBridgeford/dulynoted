//! The one page document: the shape app.js binds to, and the proof that nothing of the visitor's
//! is in it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod http_support;

use axum::http::StatusCode;
use dulynoted::page::{document, hook};
use http_support::{Fixture, get, send};

const APP_JS: &str = include_str!("../../../web/app.js");

#[test]
fn the_document_is_a_whole_html_page() {
    let page = document();
    assert!(
        page.starts_with("<!DOCTYPE html>"),
        "no doctype: {page:.40}"
    );
    assert!(page.contains("<html lang=\"en\">"));
    assert!(page.ends_with("</body></html>"));
}

#[test]
fn every_hook_the_binding_needs_is_in_the_document() {
    let page = document();
    for name in hook::ALL {
        let needle = if name.starts_with("data-") {
            format!("{name}=")
        } else {
            format!("id=\"{name}\"")
        };
        assert!(page.contains(&needle), "{name} is not in the document");
    }
    for id in [hook::ROW, hook::EDITOR, hook::CONFIRM] {
        assert!(
            page.contains(&format!("<template id=\"{id}\">")),
            "no template {id}"
        );
    }
}

#[test]
fn the_only_script_is_the_module_tag_and_nothing_is_inline() {
    let page = document();
    assert_eq!(page.matches("<script").count(), 1, "exactly one script tag");
    // The tag is empty: an inline body would need a hash in the CSP.
    assert!(page.contains("<script type=\"module\" src=\"/app.js\"></script>"));
    // No inline style, no style element, no handler attribute: the CSP allows none of them.
    assert!(!page.contains(" style="));
    assert!(!page.contains("<style"));
    let lower = page.to_lowercase();
    for (at, _) in lower.match_indices(" on") {
        let rest = &lower[at + " on".len()..];
        let name: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
        assert!(
            !rest[name.len()..].starts_with('='),
            "an on{name} handler attribute is inline script"
        );
    }
}

#[tokio::test]
async fn every_path_the_document_references_is_served() {
    let page = document();
    let mut paths: Vec<String> = Vec::new();
    for marker in ["href=\"/", "src=\"/"] {
        let mut rest = page.as_str();
        while let Some(at) = rest.find(marker) {
            let after = &rest[at + marker.len()..];
            let end = after.find('"').expect("a closing quote");
            paths.push(format!("/{}", &after[..end]));
            rest = &after[end..];
        }
    }
    assert!(
        paths.contains(&"/app.js".to_owned()),
        "no script: {paths:?}"
    );
    assert!(
        paths.contains(&"/style.css".to_owned()),
        "no css: {paths:?}"
    );

    let fixture = Fixture::new();
    for path in paths {
        let response = send(&fixture, get(&path)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}

#[test]
fn the_binding_only_reaches_for_hooks_the_document_has() {
    let page = document();

    let mut ids: Vec<String> = Vec::new();
    let mut rest = APP_JS;
    while let Some(at) = rest.find("getElementById(\"") {
        let after = &rest[at + "getElementById(\"".len()..];
        let end = after.find('"').expect("a closing quote");
        ids.push(after[..end].to_owned());
        rest = &after[end..];
    }
    assert!(ids.len() >= 10, "the scan found only {ids:?}");
    for id in ids {
        assert!(
            page.contains(&format!("id=\"{id}\"")),
            "app.js looks up #{id}, the document has no such id"
        );
    }

    let mut data: Vec<String> = Vec::new();
    let mut rest = APP_JS;
    while let Some(at) = rest.find("data-") {
        let after = &rest[at..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '-')
            .collect();
        if name.len() > "data-".len() {
            data.push(name);
        }
        rest = &rest[at + "data-".len()..];
    }
    assert!(!data.is_empty(), "app.js selects no data hooks");
    for name in data {
        assert!(
            page.contains(&format!("{name}=")),
            "app.js selects [{name}], the document has no {name}"
        );
    }
}

#[test]
fn the_document_is_identical_for_every_visitor() {
    // It takes no arguments, so there is nowhere for one visitor's data to enter.
    let render: fn() -> String = document;
    assert_eq!(render(), document());
    assert_eq!(document(), document());
}

#[test]
fn maud_escapes_the_text_the_markup_carries() {
    let page = document();
    // The one literal angle bracket in the page is escaped, which is what any interpolated text
    // would be too.
    assert!(page.contains("dulynoted pair &lt;name&gt;"));
    assert!(!page.contains("<name>"));
}
