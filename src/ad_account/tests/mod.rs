use super::*;

fn user(name: &str) -> AdUserInfo {
    AdUserInfo {
        username: name.into(),
        ..Default::default()
    }
}

#[test]
fn set_user_keeps_last_user_on_error_and_clear_resets() {
    let acct = AdAccount::default();
    assert!(matches!(acct.user_status(), (None, None)));

    acct.set_user(Ok(user("alice")));
    let (u, e) = acct.user_status();
    assert_eq!(u.unwrap().username, "alice");
    assert!(e.is_none());

    acct.set_user(Err("AUTH_BLOCKED".into()));
    let (u, e) = acct.user_status();
    assert_eq!(u.unwrap().username, "alice");
    assert_eq!(e.as_deref(), Some("AUTH_BLOCKED"));

    acct.set_user(Ok(user("bob")));
    let (u, e) = acct.user_status();
    assert_eq!(u.unwrap().username, "bob");
    assert!(e.is_none());

    acct.set_user(Err("oups".into()));
    acct.clear_user();
    assert!(matches!(acct.user_status(), (None, None)));
}

#[test]
fn pin_lifecycle() {
    let acct = AdAccount::default();
    assert!(acct.pending_pin().is_none());
    acct.start_pin(AdPin {
        pin: "ABCD".into(),
        check: "c1".into(),
        ..Default::default()
    });
    assert_eq!(acct.pending_pin().unwrap().check, "c1");
    acct.start_pin(AdPin {
        pin: "EFGH".into(),
        check: "c2".into(),
        ..Default::default()
    });
    assert_eq!(acct.pending_pin().unwrap().pin, "EFGH");
    acct.clear_pin();
    assert!(acct.pending_pin().is_none());
}

#[test]
fn errors_are_deduplicated_until_cleared() {
    let acct = AdAccount::default();
    assert!(acct.should_log_error("même erreur"));
    assert!(!acct.should_log_error("même erreur"));
    assert!(acct.should_log_error("autre erreur"));
    assert!(acct.should_log_error("même erreur"));
    acct.clear_error();
    assert!(acct.should_log_error("même erreur"));
}
