use crate::test_support::{MockAd, TestApp, get_req, send};
use axum::http::{StatusCode, header};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_assets_are_served_with_expected_types() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let router = app.router();

    let resp = send(&router, get_req("/", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("text/html")
    );
    let html = crate::test_support::body_text(resp).await;
    assert!(html.contains("AllDebrid Downloader"));
    assert!(html.contains("id=\"root\""));
    assert!(html.contains("react-app.js"));

    let resp = send(&router, get_req("/style.css", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("text/css")
    );
    let css = crate::test_support::body_text(resp).await;
    assert!(css.contains("--accent"));

    let resp = send(&router, get_req("/react-app.js", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    let js = crate::test_support::body_text(resp).await;
    assert!(js.contains("/api/ui/dashboard"));

    let resp = send(&router, get_req("/favicon.svg", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "image/svg+xml");
    let fav = crate::test_support::body_text(resp).await;
    assert!(fav.contains("<svg"));

    let resp = send(&router, get_req("/fonts/bricolage-grotesque.woff2", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "font/woff2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_route_returns_404() {
    let mock = MockAd::start().await;
    let app = TestApp::new(&mock).await;
    let resp = send(&app.router(), get_req("/does-not-exist", None)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(crate::test_support::body_text(resp).await, "Not found");
}
