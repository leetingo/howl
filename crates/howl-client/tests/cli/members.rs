//! End-to-end test running a local Howl server and real `howl-client` CLI
//! processes: admin invite, refused join without invite, member invite,
//! join with invite, non-admin denial, and admin
//! actions (server rename, member list, grant/revoke admin, remove).

use crate::common::cli::{Cli, serve};

#[test]
fn two_cli_clients_exercise_invite_refusal_and_admin_actions() {
    let dir = tempfile::tempdir().unwrap();
    let (_rt, admin) = serve(dir.path());
    let admin_link = admin.link();

    let ann_dir = dir.path().join("ann");
    let bob_dir = dir.path().join("bob");
    let cy_dir = dir.path().join("cy");

    // 1. Ann joins using the startup admin invite and becomes admin.
    let mut ann = Cli::spawn(&[
        "--silent",
        "--config",
        ann_dir.to_str().unwrap(),
        "--name",
        "Ann",
        "--invite",
        &admin_link,
    ]);
    ann.wait_for("Ann online as admin", |l| {
        l.starts_with("Ann (") && l.ends_with(", admin")
    });

    // 2. Bob tries to join without an invite -> refused with NotMember.
    let addr_str = admin.addr.clone();
    let key_hex = howl_client::hex(&admin.key.0);
    let bob_uninvited = Cli::spawn(&[
        "--silent",
        "--config",
        bob_dir.to_str().unwrap(),
        "--name",
        "Bob",
        "--server",
        &addr_str,
        "--server-key",
        &key_hex,
    ]);
    bob_uninvited.wait_for("Bob NotMember refusal", |l| {
        l.contains("Refused(NotMember)")
    });
    drop(bob_uninvited);

    // 3. Ann creates her member invite link; Bob joins with it.
    ann.send("/invite");
    let invite_line = ann.wait_for("invite printed", |l| l.starts_with("invite: howl://"));
    let member_link = invite_line.strip_prefix("invite: ").unwrap().to_owned();

    let mut bob = Cli::spawn(&[
        "--silent",
        "--config",
        bob_dir.to_str().unwrap(),
        "--name",
        "Bob",
        "--invite",
        &member_link,
    ]);
    bob.wait_for("Bob online", |l| l == "Online");
    let bob_line = ann.wait_for("Ann sees Bob", |l| l.starts_with("Bob ("));
    let bob_key = bob_line
        .split('(')
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap()
        .to_owned();

    // 4. Cy joins with the same link: a member link stays open.
    let cy = Cli::spawn(&[
        "--silent",
        "--config",
        cy_dir.to_str().unwrap(),
        "--name",
        "Cy",
        "--invite",
        &member_link,
    ]);
    cy.wait_for("Cy online", |l| l == "Online");
    drop(cy);

    // 5. Non-admin Bob tries an admin action -> denied: NotAdmin.
    bob.send("/server-name Nope");
    bob.wait_for("Bob denied NotAdmin", |l| l == "denied: NotAdmin");

    // 6. Ann renames server, lists members, grants & revokes admin on Bob, then removes Bob.
    ann.send("/server-name 杭州");
    bob.wait_for("Bob sees server rename", |l| l == "server: 杭州");

    ann.send("/members");
    ann.wait_for("members list has Bob", |l| l.contains(" Bob admin=false"));

    ann.send(&format!("/admin {bob_key}"));
    bob.wait_for("Bob promoted to admin", |l| {
        l.starts_with("Bob (") && l.ends_with(", admin")
    });

    ann.send(&format!("/unadmin {bob_key}"));
    bob.wait_for("Bob demoted", |l| {
        l.starts_with("Bob (") && !l.ends_with(", admin")
    });

    ann.send(&format!("/remove {bob_key}"));
    bob.wait_for("Bob removed", |l| l.contains("Refused(Removed)"));

    ann.send("/quit");
}
