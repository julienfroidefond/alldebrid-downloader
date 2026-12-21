use super::*;
use crate::test_support::MockAd;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn public_ip_classification() {
    assert!(is_public_ip(ip("8.8.8.8")));
    assert!(is_public_ip(ip("1.1.1.1")));
    assert!(is_public_ip(ip("2606:4700:4700::1111")));

    for blocked in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "255.255.255.255",
        "192.0.2.1",
        "198.51.100.1",
        "203.0.113.1",
        "198.18.0.1",
        "240.0.0.1",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "ff02::1",
        "2001:db8::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
        "::127.0.0.1",
        "::8.8.8.8",
        "64:ff9b::c0a8:1",
    ] {
        assert!(!is_public_ip(ip(blocked)), "{blocked} devrait être bloquée");
    }
    assert!(is_public_ip(ip("172.32.0.1")));
    // Transition IPv6 et plages obsolètes : 6to4, Teredo, site-local, discard.
    for blocked in [
        "2002:7f00:1::",
        "2002:c0a8:101::1",
        "2001:0:4136:e378:8000:63bf:3fff:fdd2",
        "fec0::1",
        "feff::1",
        "100::1",
    ] {
        assert!(!is_public_ip(ip(blocked)), "{blocked} devrait être bloquée");
    }
    // 2001:4860:: (Google) reste publique : seul 2001::/32 est Teredo.
    assert!(is_public_ip(ip("2001:4860:4860::8888")));
    assert!(is_public_ip(ip("172.15.255.255")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_url_handles_redirects_limits_and_rejects_private_targets() {
    let mock = MockAd::start().await;

    // Redirection relative acceptée (cible locale autorisée uniquement en test).
    let (_, data) = fetch_torrent_url(&format!("{}/redirect.torrent", mock.base), true)
        .await
        .unwrap();
    assert!(!data.is_empty());

    // Boucle de redirections : bornée.
    let err = fetch_torrent_url(&format!("{}/loop.torrent", mock.base), true)
        .await
        .unwrap_err();
    assert!(err.contains("Trop de redirections"));

    // Content-Length énorme : refusé avant lecture du corps.
    let err = fetch_torrent_url(&format!("{}/big.torrent", mock.base), true)
        .await
        .unwrap_err();
    assert!(err.contains("trop volumineux"));

    // En production (allow_private=false), une cible loopback/privée est refusée.
    let err = fetch_torrent_url(&format!("{}/fake.torrent", mock.base), false)
        .await
        .unwrap_err();
    assert!(err.contains("privée ou locale"), "erreur inattendue: {err}");

    // Nom d'hôte résolu vers une adresse locale (localhost) : refusé aussi.
    let local_base = mock.base.replace("127.0.0.1", "localhost");
    let err = fetch_torrent_url(&format!("{local_base}/fake.torrent"), false)
        .await
        .unwrap_err();
    assert!(err.contains("privée ou locale"), "erreur inattendue: {err}");

    // Schéma non http(s) et identifiants dans l'URL refusés.
    let err = fetch_torrent_url("ftp://example.com/a.torrent", false)
        .await
        .unwrap_err();
    assert!(err.contains("http(s)"));
    let err = fetch_torrent_url("http://user:pass@example.com/a.torrent", false)
        .await
        .unwrap_err();
    assert!(err.contains("identifiants"));
}
