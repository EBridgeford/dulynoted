//! The router in-process: every route, every status in the contract's check order, the cookie
//! rules, the sync semantics and the rate limits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod http_support;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use dulynoted::http::limits::{Limiter, MAX_KEYS};
use dulynoted_store::{Hlc, Note};
use serde_json::json;

use http_support::{
    CLIENT, Fixture, SECURITY, assert_security, cookie, credential_from, empty_sync, get, header,
    json, post, raw, send, set_cookies, text, with_client,
};

const APP_JS: &str = include_str!("../../../web/app.js");
const CORE_JS: &str = include_str!("../../../web/core.js");
const STYLE_CSS: &str = include_str!("../../../web/style.css");
const MANIFEST: &str = include_str!("../../../web/manifest.webmanifest");
const ICON_SVG: &str = include_str!("../../../web/icon.svg");
const ICON_PNG: &[u8] = include_bytes!("../../../web/icon-180.png");

#[tokio::test]
async fn static_routes_have_the_expected_type_and_body() {
    let fixture = Fixture::new();

    let response = send(&fixture, get("/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("no-cache")
    );
    assert_security(&response);
    assert!(
        response.headers().get("server").is_none(),
        "no server header may name a version"
    );
    assert_eq!(text(response).await, dulynoted::page::document());

    for (path, content_type, expected) in [
        ("/app.js", "text/javascript; charset=utf-8", APP_JS),
        ("/core.js", "text/javascript; charset=utf-8", CORE_JS),
        ("/style.css", "text/css; charset=utf-8", STYLE_CSS),
        (
            "/manifest.webmanifest",
            "application/manifest+json",
            MANIFEST,
        ),
    ] {
        let response = send(&fixture, get(path)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            header(&response, "content-type").as_deref(),
            Some(content_type),
            "{path}"
        );
        assert_eq!(
            header(&response, "cache-control").as_deref(),
            Some("no-cache")
        );
        assert_security(&response);
        assert_eq!(text(response).await, expected, "{path}");
    }

    let response = send(&fixture, get("/icon.svg")).await;
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("image/svg+xml")
    );
    assert_eq!(text(response).await, ICON_SVG);

    let response = send(&fixture, get("/icon-180.png")).await;
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("image/png")
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    assert_eq!(bytes.as_ref(), ICON_PNG);

    let response = send(&fixture, get("/sw.js")).await;
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/javascript; charset=utf-8")
    );
    let body = text(response).await;
    assert!(
        !body.contains("__BUILD__"),
        "the build token must be replaced"
    );
    let build = "dulynoted-";
    let at = body
        .find(build)
        .expect("the cache name carries the build hash");
    let hash = &body[at + build.len()..at + build.len() + 16];
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()), "{hash}");

    let response = send(&fixture, get("/robots.txt")).await;
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(text(response).await, "User-agent: *\nDisallow: /\n");

    let response = send(&fixture, get("/healthz")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(text(response).await, "ok");
}

#[tokio::test]
async fn unknown_paths_are_404_and_wrong_methods_are_405_with_allow() {
    let fixture = Fixture::new();
    // Anything the router does not serve is 404, whatever it looks like: a missing asset, an
    // API path without its method, or a prefix with nothing under it.
    for path in ["/nope", "/app.css", "/api/notes", "/api"] {
        let response = send(&fixture, get(path)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_security(&response);
        assert!(text(response).await.contains("not found"));
    }

    for (method, path, allow) in [
        (Method::POST, "/", "GET"),
        (Method::DELETE, "/healthz", "GET"),
        (Method::GET, "/api/sync", "POST"),
        (Method::GET, "/api/pair", "POST"),
        (Method::PUT, "/api/logout", "POST"),
    ] {
        let request = raw(method.clone(), path, &[("host", "notes.example")], b"");
        let response = send(&fixture, request).await;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}"
        );
        assert_eq!(
            header(&response, "allow").as_deref(),
            Some(allow),
            "{method} {path}"
        );
        assert_security(&response);
    }
}

#[tokio::test]
async fn every_status_carries_the_security_headers() {
    // Each entry is one status, reached without depending on any other.
    let fixture = Fixture::new();
    let credential = fixture.credential("phone");
    let good_cookie = cookie(&credential);

    let mut cases: Vec<(StatusCode, Request<Body>)> = vec![
        (StatusCode::OK, get("/")),
        (StatusCode::NOT_FOUND, get("/nope")),
        (
            StatusCode::METHOD_NOT_ALLOWED,
            raw(Method::POST, "/", &[("host", "notes.example")], b""),
        ),
        (
            StatusCode::FORBIDDEN,
            raw(
                Method::POST,
                "/api/pair",
                &[
                    ("host", "notes.example"),
                    ("content-type", "application/json"),
                    ("sec-fetch-site", "cross-site"),
                ],
                b"{\"code\":\"x\"}",
            ),
        ),
        (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            raw(
                Method::POST,
                "/api/sync",
                &[("host", "notes.example"), ("content-type", "text/plain")],
                b"",
            ),
        ),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            raw(
                Method::POST,
                "/api/sync",
                &[
                    ("host", "notes.example"),
                    ("content-type", "application/json"),
                    ("content-length", "3000000"),
                ],
                b"",
            ),
        ),
        (
            StatusCode::UNAUTHORIZED,
            post("/api/sync", &empty_sync(None, 0), None),
        ),
        (
            StatusCode::BAD_REQUEST,
            post("/api/sync", "{\"after\":", Some(&good_cookie)),
        ),
    ];
    for (status, request) in cases.drain(..) {
        let response = send(&fixture, request).await;
        assert_eq!(response.status(), status);
        assert_security(&response);
    }

    let broken = Fixture::broken();
    let response = send(
        &broken,
        post(
            "/api/sync",
            &empty_sync(None, 0),
            Some(&cookie(&"a".repeat(64))),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(text(response).await, "{\"error\":\"store failed\"}");

    // 429, from the pairing bucket of a fresh fixture.
    let limited = Fixture::new();
    for _ in 0..5 {
        let response = send(&limited, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = send(&limited, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_security(&response);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("12"));
}

#[tokio::test]
async fn the_checks_run_in_the_contract_order() {
    // Cross-site beats content type, size and rate.
    let fixture = Fixture::new();
    let code = fixture.code("phone");
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/pair",
            &[
                ("host", "notes.example"),
                ("content-type", "text/plain"),
                ("content-length", "3000000"),
                ("sec-fetch-site", "cross-site"),
            ],
            format!("{{\"code\":\"{code}\"}}").as_bytes(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Content type beats size and authentication.
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/sync",
            &[
                ("host", "notes.example"),
                ("content-type", "text/plain"),
                ("content-length", "3000000"),
            ],
            b"",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Size beats authentication: a declared body over the cap is refused without a cookie.
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/sync",
            &[
                ("host", "notes.example"),
                ("content-type", "application/json"),
                ("content-length", "3000000"),
            ],
            b"",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Authentication beats the body shape: malformed JSON from an unpaired client is 401.
    let response = send(&fixture, post("/api/sync", "{not json", None)).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Rate beats authentication: thirty failed attempts with a well-formed but wrong credential
    // close the address to everyone, while a request with no cookie never spends that budget.
    let limited = Fixture::new();
    let wrong = cookie(&"a".repeat(64));
    for _ in 0..30 {
        let response = send(
            &limited,
            post("/api/sync", &empty_sync(None, 0), Some(&wrong)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let good = limited.cookie("phone");
    let response = send(&limited, post("/api/sync", "{not json", Some(&good))).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("2"));

    // A refused operation is 400 and nothing is applied.
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let response = send(&fixture, post("/api/sync", "{not json", Some(&good))).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cookie_parsing_accepts_only_one_exact_shape() {
    let fixture = Fixture::new();
    let credential = fixture.credential("phone");
    let body = empty_sync(None, 0);
    let upper = credential.to_uppercase();
    let short = &credential[..63];
    let long = format!("{credential}0");

    for (label, header_value, expected) in [
        ("the exact cookie", cookie(&credential), StatusCode::OK),
        (
            "after another cookie",
            format!("a=1; {}", cookie(&credential)),
            StatusCode::OK,
        ),
        (
            "only another cookie",
            format!("other={credential}"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "uppercase hex",
            format!("__Host-dulynoted={upper}"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "63 characters",
            format!("__Host-dulynoted={short}"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "65 characters",
            format!("__Host-dulynoted={long}"),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "quoted",
            format!("__Host-dulynoted=\"{credential}\""),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "empty",
            "__Host-dulynoted=".to_owned(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "invalid then valid",
            format!("__Host-dulynoted=nope; {}", cookie(&credential)),
            StatusCode::OK,
        ),
    ] {
        let response = send(&fixture, post("/api/sync", &body, Some(&header_value))).await;
        assert_eq!(response.status(), expected, "{label}");
    }
}

#[tokio::test]
async fn cross_site_requests_are_refused() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let body = empty_sync(None, 0);

    for site in ["cross-site", "same-site", "none"] {
        let response = send(
            &fixture,
            raw(
                Method::POST,
                "/api/sync",
                &[
                    ("host", "notes.example"),
                    ("content-type", "application/json"),
                    ("cookie", good.as_str()),
                    ("sec-fetch-site", site),
                ],
                body.as_bytes(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{site}");
    }

    for origin in [
        "https://evil.example",
        "https://notes.example:8443",
        "null",
        "https://notes.example.evil.example",
    ] {
        let response = send(
            &fixture,
            raw(
                Method::POST,
                "/api/sync",
                &[
                    ("host", "notes.example"),
                    ("content-type", "application/json"),
                    ("cookie", good.as_str()),
                    ("origin", origin),
                ],
                body.as_bytes(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
    }

    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/sync",
            &[
                ("host", "notes.example"),
                ("content-type", "application/json"),
                ("cookie", good.as_str()),
                ("origin", "https://NOTES.example"),
                ("sec-fetch-site", "same-origin"),
            ],
            body.as_bytes(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn pair_sets_the_cookie_and_a_code_works_once() {
    let fixture = Fixture::new();
    let code = fixture.code("phone");
    let response = send(
        &fixture,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_security(&response);
    let cookies = set_cookies(&response);
    assert_eq!(cookies.len(), 1);
    let credential = credential_from(&cookies[0]);
    assert_eq!(
        cookies[0],
        format!(
            "__Host-dulynoted={credential}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000"
        )
    );
    assert_eq!(json(response).await, json!({ "device": "phone" }));

    // The credential the response set is the one that works.
    let response = send(
        &fixture,
        post(
            "/api/sync",
            &empty_sync(None, 0),
            Some(&cookie(&credential)),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = send(
        &fixture,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn pair_failures_cannot_be_told_apart() {
    let fixture = Fixture::new();
    let expired = fixture.code("expired");
    fixture.clock.advance(3_600_000);
    let mut bodies = Vec::new();
    for code in [
        expired,
        "AAAAA-AAAAA".to_owned(),
        String::new(),
        "not a code!".to_owned(),
    ] {
        let response = send(
            &fixture,
            post("/api/pair", &json!({ "code": code }).to_string(), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_security(&response);
        bodies.push(text(response).await);
    }
    assert_eq!(bodies[0], "{\"error\":\"invalid or expired code\"}");
    for body in &bodies[1..] {
        assert_eq!(body, &bodies[0]);
    }
}

#[tokio::test]
async fn pair_is_rate_limited_per_address_and_globally() {
    let fixture = Fixture::new();
    for attempt in 0..5 {
        let response = send(&fixture, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "attempt {attempt}"
        );
    }
    let response = send(&fixture, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("12"));

    // Sixty attempts across twelve addresses exhaust the global bucket too.
    let global = Fixture::new();
    let addresses: Vec<IpAddr> = (1..=12)
        .map(|last| IpAddr::V4(Ipv4Addr::new(198, 51, 100, last)))
        .collect();
    for (index, client) in addresses.iter().enumerate() {
        for _ in 0..5 {
            let request = with_client(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/pair")
                    .header("host", "notes.example")
                    .header("content-type", "application/json")
                    .body(Body::from("{\"code\":\"nope\"}"))
                    .expect("request"),
                *client,
            );
            let response = send(&global, request).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "address {index}");
        }
    }
    let other: IpAddr = "198.51.100.13".parse().expect("address");
    let request = with_client(
        Request::builder()
            .method(Method::POST)
            .uri("/api/pair")
            .header("host", "notes.example")
            .header("content-type", "application/json")
            .body(Body::from("{\"code\":\"nope\"}"))
            .expect("request"),
        other,
    );
    let response = send(&global, request).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("1"));
}

#[tokio::test]
async fn sync_applies_operations_in_order_and_answers_them() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let body = json!({
        "store": null,
        "after": 0,
        "ops": [
            {"op": "put", "id": "n1", "text": "hello", "createdMs": 1},
            {"op": "put", "id": "n1", "text": "hello", "createdMs": 1},
            {"op": "put", "id": "n1", "text": "again", "createdMs": 1},
            {"op": "handle", "id": "n1", "outcome": "done"},
            {"op": "unhandle", "id": "n1"},
            {"op": "delete", "id": "n1"},
            {"op": "delete", "id": "n2"},
        ],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_security(&response);
    let reply = json(response).await;

    assert_eq!(reply["store"], fixture.store_id());
    assert_eq!(reply["device"], "phone");
    assert_eq!(reply["reset"], false);
    assert_eq!(reply["more"], false);
    let results: Vec<&str> = reply["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|entry| entry["result"].as_str().expect("result"))
        .collect();
    assert_eq!(
        results,
        [
            "created",
            "unchanged",
            "edited",
            "changed",
            "unhandle",
            "deleted",
            "notFound"
        ]
        .map(|result| if result == "unhandle" {
            "changed"
        } else {
            result
        })
    );
    assert_eq!(reply["results"][0]["id"], "n1");
    let changes = reply["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["id"], "n1");
    assert_eq!(changes[0]["deleted"], true);
    assert_eq!(changes[0]["origin"], "phone");
    assert_eq!(changes[0]["rev"], reply["cursor"]);

    let store = fixture.store();
    assert!(store.get("n1").expect("get").is_none());
    assert_eq!(
        store.head_rev().expect("rev"),
        reply["cursor"].as_i64().expect("cursor")
    );
}

#[tokio::test]
async fn a_put_keeps_the_clients_created_time_within_the_servers_clock() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let now = fixture.clock.now();
    let body = json!({
        "store": null,
        "after": 0,
        "ops": [
            // Written while the phone was offline an hour ago.
            {"op": "put", "id": "past", "text": "written offline", "createdMs": now - 3_600_000},
            // A phone whose clock runs ahead cannot claim a note from the future.
            {"op": "put", "id": "ahead", "text": "clock ahead", "createdMs": now + 3_600_000},
            {"op": "put", "id": "epoch", "text": "no clock yet", "createdMs": 0},
        ],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await["results"][0]["result"], "created");

    {
        let store = fixture.store();
        assert_eq!(
            store.get("past").expect("get").expect("note").created_ms,
            now - 3_600_000
        );
        assert_eq!(
            store.get("ahead").expect("get").expect("note").created_ms,
            now
        );
        assert_eq!(
            store.get("epoch").expect("get").expect("note").created_ms,
            0
        );
        // The inbox reads oldest first, so the page's own stamp is what it shows.
        let listed: Vec<i64> = store
            .list(dulynoted_store::Status::Unhandled, 10)
            .expect("list")
            .into_iter()
            .map(|note| note.created_ms)
            .collect();
        assert_eq!(listed, [0, now - 3_600_000, now]);
    }

    // A stamp before the epoch is a shape error, and nothing is applied.
    let bad = json!({
        "store": null,
        "after": 0,
        "ops": [{"op": "put", "id": "backwards", "text": "x", "createdMs": -1}],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &bad, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let backwards = fixture.store().get("backwards").expect("get");
    assert!(backwards.is_none());
}

#[tokio::test]
async fn an_invalid_operation_applies_nothing() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let body = json!({
        "store": null,
        "after": 0,
        "ops": [
            {"op": "put", "id": "n1", "text": "hello", "createdMs": 1},
            {"op": "delete", "id": "n1", "text": "not allowed here"},
        ],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(text(response).await, "{\"error\":\"invalid request\"}");

    let store = fixture.store();
    assert_eq!(store.head_rev().expect("rev"), 0);
    let (rows, _) = store.changes_since(0, 10).expect("changes");
    assert!(rows.is_empty());
}

#[tokio::test]
async fn sync_pages_at_two_hundred_rows() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    {
        let mut store = fixture.store();
        for index in 0..250 {
            store
                .put(
                    &format!("n{index:04}"),
                    "text",
                    1_767_000_000_000,
                    "cli",
                    1_767_000_000_000 + index,
                )
                .expect("put");
        }
    }
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    let reply = json(response).await;
    let changes = reply["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 200);
    assert_eq!(reply["more"], true);
    let cursor = reply["cursor"].as_i64().expect("cursor");
    let last_rev = changes[199]["rev"].as_i64().expect("rev");
    assert_eq!(last_rev, cursor);

    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, cursor), Some(&good)),
    )
    .await;
    let reply = json(response).await;
    assert_eq!(reply["changes"].as_array().expect("changes").len(), 50);
    assert_eq!(reply["more"], false);
    assert_eq!(reply["cursor"].as_i64(), Some(250));
    assert_eq!(reply["reset"], false);
}

#[tokio::test]
async fn sync_resets_on_a_store_mismatch_and_a_future_cursor() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    {
        let mut store = fixture.store();
        store
            .put("n1", "text", 1_767_000_000_000, "cli", 1_767_000_000_000)
            .expect("put");
    }
    let store_id = fixture.store_id();

    let response = send(
        &fixture,
        post(
            "/api/sync",
            &empty_sync(Some("0000000000000000"), 0),
            Some(&good),
        ),
    )
    .await;
    let reply = json(response).await;
    assert_eq!(reply["reset"], true);
    assert_eq!(reply["changes"].as_array().expect("changes").len(), 1);

    let response = send(
        &fixture,
        post(
            "/api/sync",
            &empty_sync(Some(&store_id), 9_999),
            Some(&good),
        ),
    )
    .await;
    let reply = json(response).await;
    assert_eq!(reply["reset"], true);
    assert_eq!(reply["changes"].as_array().expect("changes").len(), 1);

    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(Some(&store_id), 1), Some(&good)),
    )
    .await;
    let reply = json(response).await;
    assert_eq!(reply["reset"], false);
    assert!(reply["changes"].as_array().expect("changes").is_empty());

    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, -1), Some(&good)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn logout_revokes_the_device_and_clears_the_cookie() {
    let fixture = Fixture::new();
    let code = fixture.code("phone");
    let response = send(
        &fixture,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    let credential = credential_from(&set_cookies(&response)[0]);
    let good = cookie(&credential);

    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = send(&fixture, post("/api/logout", "{}", Some(&good))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_security(&response);
    let cookies = set_cookies(&response);
    assert_eq!(json(response).await, json!({ "ok": true }));
    assert_eq!(
        cookies[0],
        "__Host-dulynoted=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
    );

    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_revoked_device_gets_unauthorized() {
    let fixture = Fixture::new();
    let credential = fixture.credential("phone");
    fixture.store().device_revoke("phone").expect("revoke");
    let response = send(
        &fixture,
        post(
            "/api/sync",
            &empty_sync(None, 0),
            Some(&cookie(&credential)),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(text(response).await, "{\"error\":\"not paired\"}");
}

#[tokio::test]
async fn the_cookie_is_re_sent_only_when_the_device_was_refreshed() {
    let fixture = Fixture::new();
    let credential = fixture.credential("phone");
    let good = cookie(&credential);

    // The first request writes last_seen, so the cookie comes back.
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        set_cookies(&response),
        vec![cookie_with_attributes(&credential)]
    );

    // Within the hour nothing was rewritten.
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert!(set_cookies(&response).is_empty());

    fixture.clock.advance(3_600_001);
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(set_cookies(&response).len(), 1);

    fixture.clock.advance(1_000);
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert!(set_cookies(&response).is_empty());
}

fn cookie_with_attributes(credential: &str) -> String {
    format!(
        "__Host-dulynoted={credential}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000"
    )
}

#[tokio::test]
async fn a_device_is_limited_to_240_requests_a_minute() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    let body = empty_sync(None, 0);
    for index in 0..240 {
        let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
        assert_eq!(response.status(), StatusCode::OK, "request {index}");
    }
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("1"));
}

#[tokio::test]
async fn a_pairing_guess_and_a_failed_auth_are_separate_budgets() {
    // Pairing guesses and failed authentications are different budgets: a run of wrong codes
    // from one address must never lock that address's correctly paired device out.
    let fixture = Fixture::new();
    let good = fixture.cookie("tablet");
    for _ in 0..4 {
        let response = send(&fixture, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a paired device is not locked out by pairing guesses"
    );

    // The other direction: a drained failed-auth budget leaves the pairing budget alone.
    let reversed = Fixture::new();
    let wrong = cookie(&"b".repeat(64));
    for _ in 0..30 {
        let response = send(
            &reversed,
            post("/api/sync", &empty_sync(None, 0), Some(&wrong)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let code = reversed.code("phone");
    let response = send(
        &reversed,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "pairing has its own budget"
    );
}

#[tokio::test]
async fn a_cookie_less_flood_does_not_lock_out_a_paired_device() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    for index in 0..100 {
        let response = send(&fixture, post("/api/sync", &empty_sync(None, 0), None)).await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "request {index}"
        );
    }
    let response = send(
        &fixture,
        post("/api/sync", &empty_sync(None, 0), Some(&good)),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a request without a cookie never spends the failed-auth budget"
    );
}

#[tokio::test]
async fn pair_attempts_are_spent_only_when_a_redeem_fails() {
    // A correct code still redeems after four wrong guesses from the same address.
    let fixture = Fixture::new();
    for _ in 0..4 {
        let response = send(&fixture, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let code = fixture.code("phone");
    let response = send(
        &fixture,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Five wrong guesses close the address: the correct code is refused with 429, not 403.
    let closed = Fixture::new();
    for _ in 0..5 {
        let response = send(&closed, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let code = closed.code("phone");
    let response = send(
        &closed,
        post("/api/pair", &json!({ "code": code }).to_string(), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

    // Successful redeems never consume the budget: six devices pair in a row, then a wrong code
    // is still a 403 rather than a 429.
    let many = Fixture::new();
    for index in 0..6 {
        let code = many.code(&format!("device{index}"));
        let response = send(
            &many,
            post("/api/pair", &json!({ "code": code }).to_string(), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "device {index}");
    }
    let response = send(&many, post("/api/pair", "{\"code\":\"nope\"}", None)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn every_well_formed_cookie_is_tried_in_order() {
    let fixture = Fixture::new();
    let credential = fixture.credential("phone");
    let junk = "0".repeat(64);
    let body = empty_sync(None, 0);
    let request = raw(
        Method::POST,
        "/api/sync",
        &[
            ("host", "notes.example"),
            ("content-type", "application/json"),
            ("cookie", &cookie(&junk)),
            ("cookie", &cookie(&credential)),
        ],
        body.as_bytes(),
    );
    let response = send(&fixture, request).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a junk cookie in front of a good one must not shadow it"
    );

    // More than four candidates is treated as no cookie at all.
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/sync")
        .header("host", "notes.example")
        .header("content-type", "application/json");
    for _ in 0..5 {
        builder = builder.header("cookie", cookie(&junk));
    }
    let request = with_client(
        builder.body(Body::from(body.clone())).expect("request"),
        CLIENT,
    );
    let response = send(&fixture, request).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_general_bucket_covers_every_api_request_first() {
    let fixture = Fixture::new();
    let body = empty_sync(None, 0);
    for index in 0..600 {
        let response = send(&fixture, post("/api/sync", &body, None)).await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "request {index}"
        );
    }
    let response = send(&fixture, post("/api/sync", &body, None)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "retry-after").as_deref(), Some("1"));
    assert_security(&response);

    // 403, 415 and 413 still come before the general 429.
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/sync",
            &[
                ("host", "notes.example"),
                ("content-type", "application/json"),
                ("sec-fetch-site", "cross-site"),
            ],
            b"{}",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/api/sync",
            &[
                ("host", "notes.example"),
                ("content-type", "application/json"),
                ("content-length", "3000000"),
            ],
            b"",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Another address has its own budget.
    let other: IpAddr = "198.51.100.44".parse().expect("address");
    let good = fixture.cookie("phone");
    let request = with_client(
        Request::builder()
            .method(Method::POST)
            .uri("/api/sync")
            .header("host", "notes.example")
            .header("content-type", "application/json")
            .header("cookie", good)
            .body(Body::from(body))
            .expect("request"),
        other,
    );
    let response = send(&fixture, request).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_batch_that_would_fill_the_store_is_refused_whole_with_507() {
    // One row short of the production cap: two creating puts cannot fit, and the pre-check
    // refuses the batch before the first operation runs.
    let fixture = Fixture::new();
    let head = {
        let mut store = fixture.store();
        let rows: Vec<Note> = (0..dulynoted_store::MAX_NOTES - 1)
            .map(|index| Note {
                id: format!("fill{index}"),
                created_ms: 0,
                text: "text".to_owned(),
                deleted: false,
                origin: "cli".to_owned(),
                edited_ms: 0,
                edit: Hlc::new(0, 0, "peer"),
                handled_ms: None,
                handled_outcome: None,
                handled: Hlc::new(0, 0, "peer"),
            })
            .collect();
        store.merge(&rows, http_support::NOW).expect("fill");
        store.head_rev().expect("rev")
    };
    let good = fixture.cookie("phone");
    let body = json!({
        "store": null,
        "after": 0,
        "ops": [
            {"op": "put", "id": "new1", "text": "one", "createdMs": 1},
            {"op": "put", "id": "new2", "text": "two", "createdMs": 1},
        ],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_security(&response);
    assert_eq!(text(response).await, "{\"error\":\"store full\"}");

    let store = fixture.store();
    assert!(store.get("new1").expect("get").is_none());
    assert_eq!(store.head_rev().expect("rev"), head);
}

#[tokio::test]
async fn a_batch_over_a_lowered_cap_is_answered_507() {
    // A store whose cap was lowered below the shared constant (a test hook) is refused by the
    // store itself; the API still answers 507 instead of 500.
    let fixture = Fixture::limited(1);
    let good = fixture.cookie("phone");
    let body = json!({
        "store": null,
        "after": 0,
        "ops": [
            {"op": "put", "id": "one", "text": "one", "createdMs": 1},
            {"op": "put", "id": "two", "text": "two", "createdMs": 1},
        ],
    })
    .to_string();
    let response = send(&fixture, post("/api/sync", &body, Some(&good))).await;
    assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(text(response).await, "{\"error\":\"store full\"}");
}

#[test]
fn the_limiter_map_is_capped() {
    // The router's own limiter is capped the same way; this asserts the rule without 4096 requests.
    let clock: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 1_767_000_000_000);
    let mut limiter = Limiter::new(clock);
    for index in 0..(MAX_KEYS as u32 * 2) {
        let address = IpAddr::V4(Ipv4Addr::from(index.wrapping_mul(2_654_435_761)));
        if limiter.pair_peek(address).is_err() {
            // The global bucket refuses after sixty; the address key still exists.
        }
    }
    assert!(limiter.len() <= MAX_KEYS);
    assert!(!limiter.is_empty());
}

#[tokio::test]
async fn nothing_unauthenticated_names_the_store_node_version_or_a_device() {
    let fixture = Fixture::new();
    let store_id = fixture.store_id();
    fixture.credential("phone-secret");
    let version = env!("CARGO_PKG_VERSION");

    let mut bodies = Vec::new();
    bodies.push(text(send(&fixture, get("/")).await).await);
    bodies.push(text(send(&fixture, get("/nope")).await).await);
    bodies.push(text(send(&fixture, post("/api/sync", &empty_sync(None, 0), None)).await).await);
    bodies.push(
        text(
            send(
                &fixture,
                post("/api/pair", "{\"code\":\"AAAAA-AAAAA\"}", None),
            )
            .await,
        )
        .await,
    );
    bodies.push(
        text(
            send(
                &fixture,
                raw(
                    Method::POST,
                    "/api/sync",
                    &[("host", "notes.example"), ("content-type", "text/plain")],
                    b"",
                ),
            )
            .await,
        )
        .await,
    );

    for body in &bodies {
        assert!(!body.contains(&store_id), "the store id leaked: {body}");
        assert!(!body.contains("amd"), "the node name leaked: {body}");
        assert!(
            !body.contains("phone-secret"),
            "a device name leaked: {body}"
        );
        assert!(!body.contains(version), "the version leaked: {body}");
    }
}

#[tokio::test]
async fn a_huge_undeclared_body_is_refused() {
    let fixture = Fixture::new();
    let good = fixture.cookie("phone");
    // No Content-Length: only the read can notice the size.
    let body = vec![b'a'; 2 * 1024 * 1024 + 1];
    let request = with_client(
        Request::builder()
            .method(Method::POST)
            .uri("/api/sync")
            .header("host", "notes.example")
            .header("content-type", "application/json")
            .header("cookie", good)
            .body(Body::from(body))
            .expect("request"),
        CLIENT,
    );
    let response = send(&fixture, request).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_security(&response);
}

#[tokio::test]
async fn an_unknown_query_string_does_not_change_the_route() {
    let fixture = Fixture::new();
    let response = send(&fixture, get("/healthz?probe=1")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, "ok");
    // Only GET is listed, and the query is not part of a route.
    let response = send(
        &fixture,
        raw(
            Method::POST,
            "/healthz?probe=1",
            &[("host", "notes.example")],
            b"",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header(&response, "allow").as_deref(), Some("GET"));
}

#[tokio::test]
async fn the_assets_carry_all_the_security_headers_too() {
    let fixture = Fixture::new();
    for (name, _) in SECURITY {
        for path in ["/", "/app.js", "/sw.js", "/icon-180.png", "/robots.txt"] {
            let response = send(&fixture, get(path)).await;
            assert!(
                response.headers().contains_key(name),
                "{name} missing on {path}"
            );
        }
    }
}
