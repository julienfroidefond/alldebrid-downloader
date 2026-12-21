use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

const CSS: &str = include_str!("../../assets/style.css");
const REACT_INDEX: &str = include_str!("../../frontend/dist/index.html");
const REACT_JS: &str = include_str!("../../frontend/dist/react-app.js");
const FAVICON: &str = include_str!("../../assets/favicon.svg");
const MANIFEST: &str = include_str!("../../assets/site.webmanifest");

pub async fn css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate",
            ),
        ],
        CSS,
    )
        .into_response()
}

pub async fn react_index() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate",
            ),
        ],
        REACT_INDEX,
    )
        .into_response()
}

pub async fn react_js() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate",
            ),
        ],
        REACT_JS,
    )
        .into_response()
}

pub async fn favicon() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON,
    )
        .into_response()
}

pub async fn manifest() -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MANIFEST,
    )
        .into_response()
}

pub async fn apple_touch_icon() -> Response {
    let bytes = include_bytes!("../../assets/apple-touch-icon.png");
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes.as_slice(),
    )
        .into_response()
}

pub async fn font_display() -> Response {
    let bytes = include_bytes!("../../assets/fonts/bricolage-grotesque.woff2");
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes.as_slice(),
    )
        .into_response()
}

pub async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

#[cfg(test)]
mod tests {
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
}
