use super::*;

const TASK_UNSPECIFIED: i32 = 0;
const TASK_BACKGROUND_APPLICATION: i32 = 2;

/// Only an app Launch Services started and the system hasn't placed asks for the foreground
/// role: a child process (no role), an app already placed, and a launch that stays in the
/// background keep theirs.
#[test]
fn only_an_unplaced_app_that_comes_to_the_front_raises_its_role() {
    assert!(raises(Some(TASK_DEFAULT_APPLICATION), true));
    assert!(!raises(Some(TASK_DEFAULT_APPLICATION), false));
    assert!(!raises(Some(TASK_UNSPECIFIED), true));
    assert!(!raises(Some(TASK_BACKGROUND_APPLICATION), true));
    assert!(!raises(Some(TASK_FOREGROUND_APPLICATION), true));
    assert!(!raises(None, true));
}

/// The window is made during the launch only when the task's first role is default, which
/// Launch Services gives the apps it starts: no role (an exec'd child, a test), a placed app,
/// an unread role and `RUNE_WINDOW_AFTER_LAUNCH` make it after.
#[test]
fn only_a_launch_services_launch_makes_its_window_during_the_launch() {
    assert!(early_window(Some(TASK_DEFAULT_APPLICATION), false));
    assert!(!early_window(Some(TASK_DEFAULT_APPLICATION), true));
    assert!(!early_window(Some(TASK_UNSPECIFIED), false));
    assert!(!early_window(Some(TASK_FOREGROUND_APPLICATION), false));
    assert!(!early_window(None, false));
}

/// The raised role goes back only when the app isn't the active one after its launch and the
/// role is still the one Rune set: an active app keeps it, and a role the system has set since
/// (the app left the front) is the system's.
#[test]
fn the_role_goes_back_when_the_app_is_not_active_after_the_launch() {
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, Some(TASK_FOREGROUND_APPLICATION)), Some(TASK_DEFAULT_APPLICATION));
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, true, Some(TASK_FOREGROUND_APPLICATION)), None);
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, Some(TASK_BACKGROUND_APPLICATION)), None);
    assert_eq!(gives_back(TASK_DEFAULT_APPLICATION, false, None), None);
}

/// macOS answers a task about its own role and lets it move between the roles of an app (the
/// public `task_policy_get` / `task_policy_set` with `TASK_CATEGORY_POLICY`): default, the
/// foreground, and default again, which is the way `begin` and `settle` go. It refuses "no
/// role" (a test process's own), so the role is never raised from anything but default.
#[test]
fn a_task_reads_and_sets_its_own_role() {
    assert!(role().is_some());
    assert!(set_role(TASK_DEFAULT_APPLICATION));
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert!(set_role(TASK_FOREGROUND_APPLICATION));
    assert_eq!(role(), Some(TASK_FOREGROUND_APPLICATION));
    assert!(set_role(TASK_DEFAULT_APPLICATION));
    assert_eq!(role(), Some(TASK_DEFAULT_APPLICATION));
    assert!(!set_role(TASK_UNSPECIFIED));
}

/// A test process never took the role, so a loop turn has nothing to give back.
#[test]
fn settle_does_nothing_when_no_role_was_raised() {
    settle();
    assert_eq!(RAISED_FROM.load(Ordering::Relaxed), UNRAISED);
}

/// AppKit reads the default before it looks for saved window state: once the launch has
/// registered it, the app's defaults answer yes, and a window server session isn't needed to ask.
#[test]
fn the_launch_ignores_appkits_saved_windows() {
    use objc2_foundation::{NSString, NSUserDefaults};
    ignore_saved_windows();
    assert!(NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(IGNORE_SAVED_WINDOWS)));
}

#[test]
fn begin_checks_session_synchronously_on_calling_thread() {
    let caller = std::thread::current().id();
    let mut session_thread = None;
    let mut raised = false;
    let result = begin_with(
        true,
        false,
        true,
        Some(TASK_DEFAULT_APPLICATION),
        || {
            session_thread = Some(std::thread::current().id());
            true
        },
        || {
            raised = true;
        },
    );
    let Ok(beside) = result else {
        panic!("expected Ok(Beside) when window server session check succeeds");
    };
    assert_eq!(session_thread, Some(caller));
    assert_eq!(beside.role, Some(TASK_DEFAULT_APPLICATION));
    assert!(raised);
}

#[test]
fn begin_returns_no_session_without_raising_role_when_session_check_fails() {
    let mut checked = false;
    let mut raised = false;
    let result = begin_with(
        true,
        false,
        true,
        Some(TASK_DEFAULT_APPLICATION),
        || {
            checked = true;
            false
        },
        || {
            raised = true;
        },
    );
    let Err(err) = result else {
        panic!("expected Err(NO_SESSION) when window server session check fails");
    };
    assert_eq!(err, NO_SESSION);
    assert!(checked);
    assert!(!raised);
}

#[test]
fn begin_with_plain_skips_role_elevation_while_still_checking_session() {
    let caller = std::thread::current().id();
    let mut session_thread = None;
    let mut raised = false;
    let result = begin_with(
        true,
        true,
        true,
        Some(TASK_DEFAULT_APPLICATION),
        || {
            session_thread = Some(std::thread::current().id());
            true
        },
        || {
            raised = true;
        },
    );
    let Ok(beside) = result else {
        panic!("expected Ok(Beside) when plain launch has a window server session");
    };
    assert_eq!(session_thread, Some(caller));
    assert_eq!(beside.role, Some(TASK_DEFAULT_APPLICATION));
    assert!(!raised);

    let mut failed_raised = false;
    let failed = begin_with(
        true,
        true,
        true,
        Some(TASK_DEFAULT_APPLICATION),
        || false,
        || {
            failed_raised = true;
        },
    );
    let Err(err) = failed else {
        panic!("expected Err(NO_SESSION) when plain launch lacks a window server session");
    };
    assert_eq!(err, NO_SESSION);
    assert!(!failed_raised);
}

#[test]
fn begin_only_raises_role_when_graphic_and_taking_activation_from_default_role() {
    let cases = [
        (true, true, Some(TASK_DEFAULT_APPLICATION), true),
        (false, true, Some(TASK_DEFAULT_APPLICATION), false),
        (true, false, Some(TASK_DEFAULT_APPLICATION), false),
        (true, true, Some(TASK_UNSPECIFIED), false),
        (true, true, Some(TASK_FOREGROUND_APPLICATION), false),
        (true, true, None, false),
    ];
    for (takes_activation, graphic, initial, expect_raised) in cases {
        let mut raised = false;
        let result = begin_with(
            takes_activation,
            false,
            graphic,
            initial,
            || true,
            || {
                raised = true;
            },
        );
        let Ok(beside) = result else {
            panic!("expected Ok(Beside) for takes_activation={takes_activation}, graphic={graphic}, initial={initial:?}");
        };
        assert_eq!(beside.role, initial);
        assert_eq!(
            raised, expect_raised,
            "unexpected role elevation for takes_activation={takes_activation}, graphic={graphic}, initial={initial:?}"
        );
    }
}

fn strip_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut in_line_comment = false;
    let mut block_comment = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut code = String::with_capacity(src.len());
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
                code.push('\n');
            }
            i += 1;
            continue;
        }
        if block_comment > 0 {
            if c == '/' && next == Some('*') {
                block_comment += 1;
                i += 2;
            } else if c == '*' && next == Some('/') {
                block_comment -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            code.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '\'' {
            if next == Some('\\') && chars.get(i + 3) == Some(&'\'') {
                code.extend(&chars[i..i + 4]);
                i += 4;
                continue;
            }
            if next.is_some() && next != Some('\'') && chars.get(i + 2) == Some(&'\'') {
                code.extend(&chars[i..i + 3]);
                i += 3;
                continue;
            }
        }
        if c == '/' && next == Some('/') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if c == '/' && next == Some('*') {
            block_comment = 1;
            i += 2;
            continue;
        }
        if c == '"' {
            in_string = true;
            code.push('"');
            i += 1;
            continue;
        }
        code.push(c);
        i += 1;
    }
    code
}

fn fn_span(src: &str, signature: &str) -> (usize, usize) {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("missing `{signature}` in launch.rs"));
    let rest = &src[start..];
    let open = rest
        .find('{')
        .unwrap_or_else(|| panic!("missing opening brace for `{signature}`"));
    let chars: Vec<(usize, char)> = rest[open..].char_indices().collect();
    let mut depth = 0usize;
    let mut i = 0usize;
    let mut in_line_comment = false;
    let mut block_comment = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < chars.len() {
        let (rel_byte, c) = chars[i];
        let next = chars.get(i + 1).map(|&(_, ch)| ch);
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment > 0 {
            if c == '/' && next == Some('*') {
                block_comment += 1;
                i += 2;
            } else if c == '*' && next == Some('/') {
                block_comment -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '\'' {
            if next == Some('\\') && chars.get(i + 3).map(|&(_, ch)| ch) == Some('\'') {
                i += 4;
                continue;
            }
            if next.is_some()
                && next != Some('\'')
                && chars.get(i + 2).map(|&(_, ch)| ch) == Some('\'')
            {
                i += 3;
                continue;
            }
        }
        if c == '/' && next == Some('/') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if c == '/' && next == Some('*') {
            block_comment = 1;
            i += 2;
            continue;
        }
        if c == '"' {
            in_string = true;
            i += 1;
            continue;
        }
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                return (start, start + open + rel_byte + c.len_utf8());
            }
        }
        i += 1;
    }
    panic!("unbalanced braces in `{signature}`");
}

fn fn_code_body(src: &str, signature: &str) -> String {
    let (start, end) = fn_span(src, signature);
    strip_comments(&src[start..end])
}

fn non_test_code_outside_settle(src: &str) -> String {
    let prod = src
        .split("#[cfg(test)]")
        .next()
        .expect("missing production section in launch.rs");
    let (settle_start, settle_end) = fn_span(prod, "pub(crate) fn settle(");
    let mut outside = String::with_capacity(prod.len());
    outside.push_str(&prod[..settle_start]);
    outside.push_str(&prod[settle_end..]);
    strip_comments(&outside)
}

const FORBIDDEN_PRE_APPKIT_THREADS: &[&str] = &[
    "thread::Builder",
    "thread::spawn",
    "Builder::new",
    "spawn(",
    "rune-launch-session",
    "rune-launch-symbols",
    "rune-launch-fonts",
];

fn check_no_pre_appkit_threads(src: &str) -> Result<(), String> {
    for signature in ["pub(crate) fn begin(", "pub(super) fn begin_with("] {
        let body = fn_code_body(src, signature);
        for forbidden in FORBIDDEN_PRE_APPKIT_THREADS {
            if body.contains(forbidden) {
                return Err(format!(
                    "{signature} must not spawn pre-AppKit threads (found `{forbidden}`)"
                ));
            }
        }
    }
    let outside_settle = non_test_code_outside_settle(src);
    for forbidden in FORBIDDEN_PRE_APPKIT_THREADS {
        if outside_settle.contains(forbidden) {
            return Err(format!(
                "non-test launch.rs outside `fn settle` must not spawn threads (found `{forbidden}`)"
            ));
        }
    }
    Ok(())
}

/// `begin`, `begin_with`, and every other non-test helper in `launch.rs` outside `fn settle`
/// must never spawn background threads touching CoreGraphics, AppKit, or CoreText.
/// (`settle` runs only after launch.)
#[test]
fn begin_spawns_no_pre_appkit_threads() {
    let src = include_str!("launch.rs");
    assert_eq!(check_no_pre_appkit_threads(src), Ok(()));

    let helper_mutation = src.replace(
        "fn graphic_session() -> bool {",
        "fn helper_spawn() { std::thread::spawn(|| {}); }\n\nfn graphic_session() -> bool {",
    );
    assert_ne!(helper_mutation, src);
    assert!(
        check_no_pre_appkit_threads(&helper_mutation).is_err(),
        "guard must reject thread-spawning helpers anywhere in non-test launch.rs outside `fn settle`"
    );
}
