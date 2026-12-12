#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The grants file from the command line: `agents list`, `allow` and `revoke`, and the
//! rule that only a person at a terminal can grant the write tier.

mod common;

use std::os::unix::fs::PermissionsExt;

#[test]
fn agents_allow_refuses_without_a_terminal_and_writes_nothing() {
    let temp = common::Temp::new("agents", "no-terminal");
    let run = common::run_with_stdin(
        &temp.profile(),
        None,
        &["agents", "allow", "opencode"],
        "opencode\n",
    );
    run.failed();
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert_eq!(run.stderr.lines().count(), 1, "{}", run.stderr);
    assert!(run.stderr.starts_with("whatsup: "), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("only a person at a terminal can allow this"),
        "{}",
        run.stderr
    );
    assert!(!temp.profile().join(common::GRANTS_FILE).exists());

    // Listing an absent grants file is an empty list, not a failure.
    let list = common::run(&temp.profile(), None, &["agents", "list"]);
    list.success();
    assert_eq!(list.stdout, "");
    assert_eq!(list.stderr, "");
}

#[test]
fn agents_list_shows_every_client_and_revoke_removes_one_at_a_time() {
    let temp = common::Temp::new("agents", "list-revoke");
    common::write_grants(&temp.profile(), &[("opencode", true), ("quiet", false)]);

    let list = common::run(&temp.profile(), None, &["agents", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        "client=opencode write=true\nclient=quiet write=false\n"
    );

    let revoke = common::run(&temp.profile(), None, &["agents", "revoke", "opencode"]);
    revoke.success();
    assert_eq!(revoke.stdout, "client=opencode write=false\n");
    // The rewrite is atomic and locked down.
    let file = temp.profile().join(common::GRANTS_FILE);
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!file.with_extension("json.new").exists());

    let list = common::run(&temp.profile(), None, &["agents", "list"]);
    list.success();
    assert_eq!(list.stdout, "client=quiet write=false\n");

    // Revoking a client that is not there changes nothing and is not an error.
    let again = common::run(&temp.profile(), None, &["agents", "revoke", "nobody"]);
    again.success();
    assert_eq!(again.stdout, "client=nobody write=false\n");
    let list = common::run(&temp.profile(), None, &["agents", "list"]);
    list.success();
    assert_eq!(list.stdout, "client=quiet write=false\n");
}

#[test]
fn a_malformed_grants_file_is_one_sentence_naming_it() {
    let temp = common::Temp::new("agents", "malformed");
    std::fs::create_dir_all(temp.profile()).unwrap();
    let file = temp.profile().join(common::GRANTS_FILE);
    std::fs::write(&file, "not json").unwrap();

    let list = common::run(&temp.profile(), None, &["agents", "list"]);
    list.failed();
    assert!(list.stdout.is_empty(), "{}", list.stdout);
    assert_eq!(list.stderr.lines().count(), 1, "{}", list.stderr);
    assert!(list.stderr.contains(common::GRANTS_FILE), "{}", list.stderr);

    let revoke = common::run(&temp.profile(), None, &["agents", "revoke", "opencode"]);
    revoke.failed();
    assert!(
        revoke.stderr.contains(common::GRANTS_FILE),
        "{}",
        revoke.stderr
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "not json");
}

#[test]
fn the_client_name_rule_is_the_account_name_rule() {
    let temp = common::Temp::new("agents", "names");
    for bad in ["OpenCode", "open_code", "", "a b", &"a".repeat(33)] {
        let run = common::run(&temp.profile(), None, &["agents", "revoke", bad]);
        run.failed();
        assert!(
            run.stderr.contains("client name"),
            "{bad:?}: {}",
            run.stderr
        );
    }
    assert!(!temp.profile().join(common::GRANTS_FILE).exists());
}
