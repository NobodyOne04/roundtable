use super::*;
use std::process::Command as Std;

const REPO: &str = "github.com/nobodyone04/nvim";

fn fixture(name: &str) -> Vec<PEvent> {
    let path = format!(
        "{}/tests/fixtures/agy-1.6.6-{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut parser = Parser::new(Kind::Agy);
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .flat_map(|l| parser.line(l))
        .collect()
}

fn reply(events: &[PEvent]) -> String {
    let text = |e: &PEvent| match e {
        PEvent::TextDelta(t) => Some(t.clone()),
        _ => None,
    };
    events.iter().filter_map(text).collect()
}

fn usage(input: u64, output: u64) -> Option<PEvent> {
    Some(PEvent::Usage {
        input,
        output,
        cost_usd: None,
        estimated: false,
    })
}

#[test]
fn recorded_two_turns_and_a_refused_one() {
    let session = PEvent::Session("6ba95449-4ad8-4639-959f-176511dc9f0a".into());
    let first = fixture("turn1");
    assert_eq!(first[0], session);
    assert_eq!(
        first[1],
        PEvent::Tool("read_file /tmp/repo/calc.py".into()),
        "{first:?}"
    );
    assert!(reply(&first).contains("instead of adding them"));
    // Fresh and cached input of both steps.
    assert_eq!(first.last().cloned(), usage(13280 + 2272 + 11225, 957));

    let second = fixture("turn2");
    assert_eq!(second[0], session, "same conversation on resume");
    assert_eq!(reply(&second).trim(), "walrus");
    // This turn's own tokens: `result` says 30038, the whole conversation's.
    assert_eq!(second.last().cloned(), usage(14486, 50));

    let refused = fixture("refused");
    assert!(
        refused.contains(&PEvent::Failed(
            "agy gave no answer: refused read_file".into()
        )),
        "an empty success is a failed turn: {refused:?}"
    );
}

#[test]
fn a_subagents_text_is_not_the_reply_and_a_failed_result_is_a_failure() {
    let mut parser = Parser::new(Kind::Agy);
    parser.line(r#"{"event":"init","conversation_id":"main"}"#);
    let sub = r#"{"event":"step_update","step_update":{"conversation_id":"sub","step_type":"agent_response","text_delta":"x","usage":{"input_tokens":3,"output_tokens":2}}}"#;
    assert_eq!(parser.line(sub), vec![]);
    let end = parser.line(r#"{"event":"result","result":{"status":"ERROR","response":"half"}}"#);
    assert_eq!(end[0], PEvent::Failed("agy gave no answer (ERROR)".into()));
    assert_eq!(end.last().cloned(), usage(3, 2), "its tokens count");
}

#[test]
fn github_urls_name_one_repo_and_anything_else_none() {
    for url in [
        "git@github.com:NobodyOne04/nvim.git\n",
        "ssh://git@github.com/NobodyOne04/nvim",
        "https://github.com/nobodyone04/nvim.git/",
    ] {
        assert_eq!(github_repo(url).as_deref(), Some(REPO), "{url}");
    }
    for url in [
        "https://github.com.evil.test/nobodyone04/nvim",
        "https://evil.test/github.com/nobodyone04/nvim",
        "git@github.com:nobodyone04/nvim/more",
        "/Users/me/nvim",
        "",
    ] {
        assert_eq!(github_repo(url), None, "{url}");
    }
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Std::new("git").args(args).current_dir(dir).output();
    assert!(ok.unwrap().status.success(), "{args:?}");
}

/// A turn in a checkout whose `origin` is `REPO`.
fn turn(root: &Path) -> Turn {
    git(root, &["init", "-q"]);
    let url = format!("https://{REPO}.git");
    git(root, &["remote", "add", "origin", &url]);
    Turn {
        cmd: "agy".into(),
        prompt: "secret plan".into(),
        session: Some("conv".into()),
        cwd: root.join("sub"),
        mirror: true,
        outside_repo: false,
        model: Some("gemini-helium-high".into()),
        writable: false,
        permission_mode: None,
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec![],
        agy: Some(Seat {
            repos: vec![REPO.into()],
            home: "/private/home".into(),
            root: root.into(),
        }),
    }
}

#[test]
fn a_turn_starts_only_read_only_in_a_mirror_of_a_listed_repo_without_agy_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let ok = turn(dir.path());
    assert_eq!(refusal(&ok), None);

    let refused = |change: &dyn Fn(&mut Turn)| {
        let mut turn = ok.clone();
        change(&mut turn);
        refusal(&turn).unwrap_or_default()
    };
    assert!(refused(&|t| t.writable = true).contains("read-only"));
    assert!(refused(&|t| t.mirror = false).contains("mirror"));
    assert!(refused(&|t| t.agy = None).contains("no seat"));
    let other = |t: &mut Turn| {
        t.agy.as_mut().unwrap().repos = vec!["github.com/nobodyone04/other".into()];
    };
    assert!(refused(&other).contains("not in its `repos`"));

    // In the launch folder, in the root above it, and as a dangling link.
    for at in ["sub/.gemini", ".agents"] {
        let path = dir.path().join(at);
        std::os::unix::fs::symlink("/nowhere", &path).unwrap();
        assert!(refusal(&ok).unwrap().contains("hooks"), "{at}");
        std::fs::remove_file(path).unwrap();
    }
    git(dir.path(), &["remote", "remove", "origin"]);
    assert!(refusal(&ok).unwrap().contains("origin"));
}

#[test]
fn the_command_denies_every_write_and_gets_a_private_home_and_a_short_environment() {
    let dir = tempfile::tempdir().unwrap();
    let turn = turn(dir.path());
    let (cmd, input) = super::super::command(Kind::Agy, &turn);
    let cmd = cmd.as_std();
    let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
    let after = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].to_string();
    assert_eq!(after("--mode"), "plan");
    assert_eq!(after("--model"), "gemini-helium-high");
    assert_eq!(after("--conversation"), "conv");
    assert!(args.iter().any(|a| a == "--sandbox"));
    assert_eq!(args.last().unwrap(), "-p=");
    assert!(!args.iter().any(|a| a.contains("skip-permissions")));
    let settings: Value = serde_json::from_str(&after("--settings")).unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        json!([format!("read_file({}/**)", dir.path().display())])
    );
    let denied = settings["permissions"]["deny"].to_string();
    for tool in [
        "command",
        "write_file",
        "edit_file",
        "execute_url",
        "read_url",
        "mcp",
    ] {
        assert!(denied.contains(&format!("\"{tool}(*)\"")), "{tool}");
    }
    let env: Vec<_> = cmd.get_envs().collect();
    assert!(env.contains(&("HOME".as_ref(), Some("/private/home".as_ref()))));
    assert!(
        env.iter()
            .all(|(k, _)| *k == "HOME" || ENV.iter().any(|e| k == e))
    );
    // The prompt is on stdin, never on the command line.
    assert!(!args.iter().any(|a| a.contains("secret plan")));
    assert!(String::from_utf8(input).unwrap().contains("secret plan"));
}

#[test]
fn the_login_is_linked_and_a_missing_one_is_said() {
    let (user, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let why = link_login(user.path(), home.path()).unwrap_err();
    assert!(why.contains("not logged in"), "{why}");
    for rel in LOGIN {
        std::fs::create_dir_all(user.path().join(rel).parent().unwrap()).unwrap();
        std::fs::write(user.path().join(rel), "login").unwrap();
    }
    // A copy agy left in place of a link is replaced.
    std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
    std::fs::write(home.path().join(LOGIN[0]), "copy").unwrap();
    for _ in 0..2 {
        link_login(user.path(), home.path()).unwrap();
        for rel in LOGIN {
            let at = std::fs::read_link(home.path().join(rel)).unwrap();
            assert_eq!(at, user.path().join(rel));
        }
    }
    assert!(!home.path().join(KEYCHAINS).exists(), "none to link");
}
