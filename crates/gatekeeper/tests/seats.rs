//! Seat codes and the preview of invites: the real server and `gk-client` together.

use futures_util::future::join_all;
use gatekeeper::{audit::Kind, store::users};
use gk_client::{
    join::{join, look_up},
    keys::load_key,
    profile::Profile,
    tunnel::Tunnel,
};
use gk_policy::{BlockSettings, Target};
use gk_proto::{invite::InviteFor, join::Person};
use harness::{
    Client, Server, detail,
    gateway::{Gateway, listed},
    management::{delete, fixture, get, post, put, refused, user_change, with_fields},
    new_profile, pass,
    upstream::Upstream,
    write,
};
use http::Method;
use jiff::{Timestamp, ToSpan as _};
use seats::{
    MINUTE, code_of, entries, named_in_changes, person, refusals, seat_code, try_join, usernames,
};
use serde_json::{Value, json};

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod seats {
    use std::{path::Path, time::Duration};

    use gatekeeper::{audit::Kind, state::AppState};
    use gk_client::{ClientError, join::join, profile::Profile};
    use gk_proto::{invite::Invite, join::Person};
    use jiff::{Timestamp, ToSpan as _};
    use serde_json::{Value, json};

    use super::harness::{
        Client, Server, audit, detail,
        management::{get, post, with_fields},
        new_profile, write,
    };

    /// Longer than the time in which attempts count.
    pub const MINUTE: Duration = Duration::from_secs(61);

    /// A new seat code, valid for a day, that leads to this server. `changes` are fields of the
    /// request.
    pub async fn seat_code(server: &Server, admin: &Client, seats: u32, changes: Value) -> Invite {
        let expires_at = (Timestamp::now() + 24.hours()).as_millisecond();
        let new = json!({
            "seats": seats, "expires_at": expires_at, "access_ends_at": null, "group_ids": [],
        });
        let new = with_fields(new, &changes);
        let created = post(admin, "admin/seat-invites", &new).await;
        assert_eq!(created["expires_at"], new["expires_at"]);
        let invite = created["invite"].as_str().expect("an invite");
        let mut invite = Invite::decode(invite).expect("valid");
        let address = server.running().address();
        invite.host = address.ip().to_string();
        invite.port = address.port();
        invite
    }

    pub fn person(username: &str) -> Person {
        Person {
            first_name: " Carol ".to_owned(),
            last_name: "Jones".to_owned(),
            username: username.to_owned(),
        }
    }

    pub async fn try_join(
        invite: &Invite,
        dir: &Path,
        username: &str,
    ) -> Result<Profile, ClientError> {
        let person = Some(person(username));
        Box::pin(join(invite, new_profile(dir), person, None)).await
    }

    /// The code with which the server refused it.
    pub fn code_of<T>(result: Result<T, ClientError>) -> String {
        match result {
            Err(ClientError::Refused { code, .. }) => code,
            Err(error) => panic!("{error}"),
            Ok(_) => panic!("it was not refused"),
        }
    }

    /// The reasons of the refused invites in the log of the realm.
    pub async fn refusals(state: &AppState) -> Vec<String> {
        let refused = audit(state, Kind::InviteRefused).await;
        let reason = |entry| {
            let detail = detail(entry);
            detail["reason"].as_str().expect("a reason").to_owned()
        };
        refused.iter().map(reason).collect()
    }

    /// How many entries the log of the realm has.
    pub async fn entries(state: &AppState) -> i64 {
        let count = "SELECT count(*) FROM audit_event";
        write(
            state,
            move |t| Ok(t.query_row(count, [], |row| row.get(0))?),
        )
        .await
    }

    /// Which of `people` each audited change of the group names, without the entry that created it.
    pub async fn named_in_changes<'a>(
        server: &Server,
        group: &str,
        people: &[&'a str],
    ) -> Vec<Vec<&'a str>> {
        let mut changes = Vec::new();
        for entry in server.audit(Kind::AdminChanged).await {
            let object = detail(&entry)["object"].clone();
            let text = format!("{} {}", entry.target.unwrap_or_default(), entry.detail);
            let words: Vec<_> = text.split(|c: char| !c.is_alphanumeric()).collect();
            if object == "group" && words.contains(&group) {
                let named = people.iter().filter(|name| words.contains(name));
                changes.push(named.copied().collect());
            }
        }
        changes.split_off(1)
    }

    pub async fn usernames(admin: &Client) -> Vec<String> {
        let users = get(admin, "admin/users").await;
        let users = users.as_array().expect("a list").iter();
        let name = |user: &Value| user["username"].as_str().expect("text").to_owned();
        users.map(name).collect()
    }

    /// Runs `gatekeeper` in `folder` on a terminal and types each answer once its question is there.
    /// Returns all that the terminal has shown.
    #[cfg(target_os = "linux")]
    pub async fn talk(args: &str, folder: &Path, dialogue: &[(&str, &str)]) -> String {
        use std::process::Stdio;

        use tokio::{
            io::{AsyncReadExt as _, AsyncWriteExt as _},
            process::Command,
        };

        use super::harness::in_time;

        let command = format!("{} {args}", env!("CARGO_BIN_EXE_gatekeeper"));
        let mut child = Command::new("script")
            .args(["-qec", &command, "/dev/null"])
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("`script` of util-linux");
        let mut keyboard = child.stdin.take().expect("piped");
        let mut screen = child.stdout.take().expect("piped");
        let mut shown = String::new();
        let talk = async {
            for (question, answer) in dialogue {
                wait_for(question, &mut screen, &mut shown).await;
                let line = format!("{answer}\n");
                keyboard.write_all(line.as_bytes()).await.expect("typed");
            }
            screen.read_to_string(&mut shown).await.expect("UTF-8");
        };
        in_time("the end of the dialogue", talk).await;
        shown
    }

    /// Adds to `shown` what comes until `question` is there.
    #[cfg(target_os = "linux")]
    async fn wait_for(
        question: &str,
        screen: &mut tokio::process::ChildStdout,
        shown: &mut String,
    ) {
        use tokio::io::AsyncReadExt as _;

        let answered = shown.len();
        while !shown[answered..].contains(question) {
            let mut piece = [0; 1024];
            let length = screen.read(&mut piece).await.expect("readable");
            assert!(length > 0, "ended before {question:?}: {shown}");
            shown.push_str(&String::from_utf8_lossy(&piece[..length]));
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn on_a_terminal_a_seat_code_asks_who_you_are_until_the_name_is_free() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let invite = seat_code(&server, &admin, 2, json!({})).await.encode();
    let join = format!("join {invite} --dir client");
    let dialogue = [
        ("You are joining Tenant a\r\nFirst name: ", ""),
        ("First name: ", "Carol"),
        ("Last name: ", "Jones"),
        ("Login name: ", "Carol J"),
        ("The name join is reserved.\r\nLogin name: ", "alice"),
        ("New passphrase for the key, or nothing for none: ", ""),
        ("This name is already taken.\r\nLogin name: ", "carol"),
    ];
    let shown = Box::pin(seats::talk(&join, dir.path(), &dialogue)).await;
    assert!(shown.contains("Joined as a/carol."), "{shown}");
    assert_eq!(usernames(&admin).await, ["alice", "carol"]);

    // A name that can never work is refused before the passphrase is typed.
    let who = "--first-name Eve --last-name Jones --username Bad.Name --profile other";
    let join = format!("{join} {who}");
    let shown = Box::pin(seats::talk(&join, dir.path(), &[])).await;
    assert!(shown.contains("The name join is reserved."), "{shown}");
    assert!(!shown.contains("passphrase"), "{shown}");
    server.stop().await;
}

#[tokio::test]
async fn a_seat_makes_a_user_with_the_groups_and_the_end_date_of_the_code() {
    let gateway = Gateway::start().await;
    let server = &gateway.server;
    let upstream = Upstream::start().await;
    let endpoint = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[endpoint]).await;
    let team = gateway.group("team", ["dave", "eve"]).await;
    gateway.group("other", ["dave", "eve"]).await;
    let group = (Target::Group { group_id: team }, BlockSettings::default());
    gateway.policy(vec![group, gateway.pool()], &[(0, 1)]).await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");

    let end = (Timestamp::now() + 48.hours()).as_millisecond();
    let changes = json!({"access_ends_at": end, "group_ids": [team]});
    let invite = seat_code(server, &admin, 3, changes).await;
    assert!(matches!(invite.kind, InviteFor::Seat));
    let mut profile = None;
    for username in ["carol", "frank"] {
        let joined = try_join(&invite, dir.path(), username).await;
        profile = Some(joined.expect("a free seat"));
    }
    let profile: Profile = profile.expect("joined");
    assert_eq!(
        (&*profile.username, profile.is_admin),
        ("a/frank", false),
        "never an admin"
    );
    // In force at once: the group's models.
    let key = load_key(&profile, None).expect("no passphrase");
    let frank = Client::new(Tunnel::start(profile, key));
    frank.connected().await;
    assert_eq!(listed(&frank).await, ["m"]);
    let answer = refused(&frank, Method::GET, "admin/users", "").await;
    assert_eq!(answer, (403, "admin_key_required".to_owned()));

    let users = get(&admin, "admin/users").await;
    let users = users.as_array().expect("a list");
    let frank = users.iter().find(|user| user["username"] == "frank");
    let frank = frank.expect("created");
    assert_eq!(
        (
            &frank["display_name"],
            &frank["ends_at"],
            &frank["group_ids"]
        ),
        (&json!("Carol Jones"), &json!(end), &json!([team]))
    );

    delete(&admin, &format!("admin/users/{}", frank["id"])).await;
    let codes = get(&admin, "admin/seat-invites").await;
    let [code] = &codes.as_array().expect("a list")[..] else {
        panic!("{codes}")
    };
    let names = |value: &Value| {
        let fields = value.as_object().expect("an object");
        fields.keys().cloned().collect::<Vec<_>>()
    };
    let golden = &fixture("seat_invites")[0];
    assert_eq!(names(code), names(golden));
    assert_eq!(names(&code["joined"][0]), names(&golden["joined"][0]));
    assert_eq!(
        (&code["seats"], &code["used"], &code["created_by"]),
        (&json!(3), &json!(2), &json!("alice"))
    );
    assert_eq!(
        (
            &code["access_ends_at"],
            &code["group_ids"],
            &code["closed_at"]
        ),
        (&json!(end), &json!([team]), &Value::Null)
    );
    let joined = code["joined"].as_array().expect("a list").iter();
    let joined: Vec<_> = joined
        .map(|seat| (seat["username"].clone(), seat["deleted"].clone()))
        .collect();
    assert_eq!(
        joined,
        [
            ("carol".into(), false.into()),
            ("frank".into(), true.into())
        ]
    );

    let used = &server.audit(Kind::InviteUsed).await[0];
    assert_eq!(used.target.as_deref(), Some("carol"));
    assert_eq!(
        detail(used),
        json!({"is_admin": false, "seat_invite": code["id"], "created_by": "alice"})
    );
    gateway.stop().await;
}

/// A group may have thousands of members.
#[tokio::test]
async fn the_entry_of_a_user_who_is_added_to_a_group_names_no_other_member() {
    let gateway = Gateway::start().await;
    let server = &gateway.server;
    let team = gateway.group("team", ["dave", "eve"]).await;
    let other = gateway.group("other", ["dave", "eve"]).await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");

    let invite = seat_code(server, &admin, 1, json!({"group_ids": [team]})).await;
    let joined = try_join(&invite, dir.path(), "carol").await;
    joined.expect("a free seat");
    let carol = server.user("carol").await;
    let groups = json!({"group_ids": [team, other]});
    let change = with_fields(user_change(true, None), &groups);
    put(&admin, &format!("admin/users/{carol}"), &change).await;

    for (group, how) in [("team", "by seat code"), ("other", "on the Users page")] {
        let named = named_in_changes(server, group, &["carol", "dave", "eve"]).await;
        assert_eq!(named, [["carol"]], "{group}, {how}");
    }
    gateway.stop().await;
}

#[tokio::test]
async fn the_last_seat_goes_to_one_of_two() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let invite = seat_code(&server, &admin, 1, json!({})).await;
    let (carol, frank) = tokio::join!(
        try_join(&invite, dir.path(), "carol"),
        try_join(&invite, dir.path(), "frank")
    );
    let (winner, refused) = match (carol, frank) {
        (Ok(_), refused) => ("carol", refused),
        (refused, Ok(_)) => ("frank", refused),
        (Err(first), Err(second)) => panic!("{first}, {second}"),
    };
    assert_eq!(code_of(refused), "invalid_invite");
    assert_eq!(usernames(&admin).await, ["alice", winner]);
    assert_eq!(refusals(server.state()).await, ["full"]);
    server.stop().await;
}

#[tokio::test]
async fn a_name_that_is_taken_and_a_full_quota_use_no_seat_and_are_no_failed_attempts() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let invite = seat_code(&server, &admin, 1, json!({})).await;
    for _ in 0..4 {
        let taken = try_join(&invite, dir.path(), "alice").await;
        assert_eq!(code_of(taken), "name_taken");
    }
    server.change_tenant("a", "max_users = 1").await;
    for _ in 0..4 {
        let full = try_join(&invite, dir.path(), "carol").await;
        assert_eq!(code_of(full), "quota_reached");
    }
    assert_eq!(usernames(&admin).await, ["alice"]);
    // Neither do those that the server cannot make a user of.
    let nameless = Person {
        last_name: " ".to_owned(),
        ..person("carol")
    };
    for (invite, person) in [
        (&invite, person("Not a name")),
        (&invite, nameless),
        (&server.invite("bob", false).await, person("bob")),
    ] {
        let refused = join(invite, new_profile(dir.path()), Some(person), None).await;
        assert_eq!(code_of(refused), "invalid_request");
    }
    assert_eq!(get(&admin, "admin/seat-invites").await[0]["used"], 0);
    // Repeats are only counted.
    assert_eq!(refusals(server.state()).await, ["name_taken", "quota"]);
    server.change_tenant("a", "max_users = NULL").await;
    let joined = try_join(&invite, dir.path(), "carol").await;
    assert_eq!(joined.expect("the seat is free").username, "a/carol");
    server.stop().await;
}

#[tokio::test]
async fn a_code_that_leads_nowhere_is_not_valid_whatever_the_reason() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let state = server.state();
    let mut codes = Vec::new();
    for _ in 0..6 {
        codes.push(seat_code(&server, &admin, 1, json!({})).await);
    }
    let close = "admin/seat-invites/1/close";
    let closed = post(&admin, close, &Value::Null).await;
    assert!(closed["closed_at"].is_i64(), "{closed}");
    assert_eq!(post(&admin, close, &Value::Null).await, closed, "again");
    write(state, |t| {
        t.execute("UPDATE seat_invite SET expires_at = 1 WHERE id = 2", [])?;
        t.execute("UPDATE seat_invite SET access_ends_at = 1 WHERE id = 3", [])?;
        Ok(())
    })
    .await;
    codes[3].code = [7; 32];

    let reasons = [
        "closed",
        "expired",
        "expired",
        "unknown",
        "tenant_suspended",
        "tenant_ended",
    ];
    for (invite, reason) in codes.iter().zip(reasons) {
        let change = match reason {
            "tenant_suspended" => "suspended = 1",
            "tenant_ended" => "suspended = 0, ends_at = 1",
            _ => "suspended = 0",
        };
        server.change_tenant("a", change).await;
        let looked = code_of(look_up(invite).await);
        let joined = code_of(try_join(invite, dir.path(), "carol").await);
        assert_eq!([looked, joined], ["invalid_invite"; 2], "{reason}");
        // With those of the next one it would be too many. This ends the tunnel of alice.
        pass(MINUTE).await;
    }
    let refused = refusals(state).await;
    for reason in reasons {
        assert!(refused.iter().any(|r| r == reason), "{reason}: {refused:?}");
    }
    let users = write(state, |t| Ok(users::count(t)?)).await;
    assert_eq!(users, 1, "only alice");
    server.stop().await;
}

#[tokio::test]
async fn a_class_joins_from_one_address_and_the_sixth_wrong_code_is_refused() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let mut invite = seat_code(&server, &admin, 20, json!({})).await;
    let class = (0..20).map(|n| {
        let (invite, dir) = (&invite, dir.path());
        async move {
            let preview = look_up(invite).await.expect("a place");
            assert_eq!(preview.organization.as_deref(), Some("Tenant a"));
            let joined = try_join(invite, dir, &format!("pupil-{n}")).await;
            joined.expect("a seat");
        }
    });
    let begun = tokio::time::Instant::now();
    join_all(class).await;
    assert!(begun.elapsed() < MINUTE, "{:?}", begun.elapsed());
    assert_eq!(usernames(&admin).await.len(), 21);

    invite.code = [7; 32];
    for n in 1..=6 {
        let expected = if n <= 5 {
            "invalid_invite"
        } else {
            "join_rate_limited"
        };
        assert_eq!(code_of(look_up(&invite).await), expected, "number {n}");
    }
    pass(MINUTE).await;
    assert_eq!(code_of(look_up(&invite).await), "invalid_invite");
    server.stop().await;
}

#[tokio::test]
async fn a_look_at_an_invite_names_the_organization_and_changes_nothing() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let seat = seat_code(&server, &admin, 1, json!({})).await;
    let bob = server.invite("bob", false).await;
    let anna = server.invite("service/anna", true).await;
    let (state, service) = (server.state(), server.realm("service"));
    let before = (entries(state).await, entries(&service).await);
    for (invite, expected) in [
        (&seat, Some("Tenant a")),
        (&bob, Some("Tenant a")),
        (&anna, None),
    ] {
        for _ in 0..2 {
            let preview = look_up(invite).await.expect("valid");
            assert_eq!(preview.organization.as_deref(), expected);
        }
    }
    assert_eq!((entries(state).await, entries(&service).await), before);
    assert_eq!(usernames(&admin).await, ["alice", "bob"]);
    // All of them still work.
    try_join(&seat, dir.path(), "carol").await.expect("a seat");
    for (invite, passphrase) in [(&bob, None), (&anna, Some("secret"))] {
        let joined = join(invite, new_profile(dir.path()), None, passphrase).await;
        joined.expect("the invite is unused");
    }
    server.stop().await;
}
