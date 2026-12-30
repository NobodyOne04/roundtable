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
fn a_turn_starts_only_in_a_listed_repo_and_a_read_only_one_only_without_agy_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let ok = turn(dir.path());
    assert_eq!(refusal(&ok), None);

    let refused = |change: &dyn Fn(&mut Turn)| {
        let mut turn = ok.clone();
        change(&mut turn);
        refusal(&turn).unwrap_or_default()
    };
    assert!(refused(&|t| t.agy = None).contains("no seat"));
    let other = |t: &mut Turn| {
        t.agy.as_mut().unwrap().repos = vec!["github.com/nobodyone04/other".into()];
    };
    assert!(refused(&other).contains("not in its `repos`"));
    let other_writer = |t: &mut Turn| {
        t.writable = true;
        other(t);
    };
    assert!(refused(&other_writer).contains("not in its `repos`"));

    // In the launch folder, in the root above it, and as a dangling link.
    for at in ["sub/.gemini", ".agents"] {
        let path = dir.path().join(at);
        std::os::unix::fs::symlink("/nowhere", &path).unwrap();
        assert!(refusal(&ok).unwrap().contains("hooks"), "{at}");
        let mut writer = ok.clone();
        writer.writable = true;
        assert_eq!(
            refusal(&writer),
            None,
            "the owner's own setup, as for the others"
        );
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
fn a_mirror_with_a_link_out_of_it_is_refused() {
    use std::os::unix::fs::symlink;
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::create_dir_all(dir.path().join("sub/deep")).unwrap();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    std::fs::write(out.path().join("secret"), "s").unwrap();
    let ok = turn(dir.path());
    symlink("../../a.txt", dir.path().join("sub/deep/inside")).unwrap();
    assert_eq!(refusal(&ok), None, "a link inside the repo is fine");
    let link = dir.path().join("sub/deep/leak");
    for to in [
        out.path().join("secret"),
        out.path().to_path_buf(),
        "/nowhere".into(),
    ] {
        symlink(&to, &link).unwrap();
        assert!(refusal(&ok).unwrap().contains("leads out"), "{to:?}");
        std::fs::remove_file(&link).unwrap();
    }
}

fn bridge() -> AskBridge {
    AskBridge {
        exe: "/bin/roundtable".into(),
        socket: "/tmp/s".into(),
        caller: "helium".into(),
        token: "TOKEN".into(),
        config_file: "/tmp/c.json".into(),
    }
}

fn settings(turn: &Turn) -> (Vec<String>, Value) {
    let (cmd, _) = super::super::command(Kind::Agy, turn);
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.iter().any(|a| a == "--no-server"), "in every turn");
    let at = args.iter().position(|a| a == "--settings").unwrap() + 1;
    let settings = serde_json::from_str(&args[at]).unwrap();
    (args, settings)
}

#[test]
fn the_writer_edits_with_the_owners_home_and_runs_commands_only_in_the_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = turn(dir.path());
    turn.writable = true;
    let (args, writer) = settings(&turn);
    assert_eq!(args[0], "--gemini_dir=/private/home/.gemini");
    assert!(args.windows(2).any(|w| w == ["--mode", "accept-edits"]));
    assert!(args.iter().any(|a| a == "--sandbox"));
    assert!(!args.iter().any(|a| a.contains("skip-permissions")));
    assert_eq!(writer["toolPermission"], "proceed-in-sandbox");
    assert_eq!(writer["enableTerminalSandbox"], true);
    let (cmd, _) = super::super::command(Kind::Agy, &turn);
    assert!(cmd.as_std().get_envs().all(|(k, _)| k != "HOME"), "kept");

    turn.permission_mode = Some("plan".into());
    let (args, plan) = settings(&turn);
    assert!(args.windows(2).any(|w| w == ["--mode", "plan"]));
    assert_eq!(plan["toolPermission"], "request-review");
}

#[test]
fn a_turn_that_may_ask_gets_only_roundtables_tool_and_its_note_leads_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut turn = turn(dir.path());
    turn.ask = Some(bridge());
    turn.note = Some("you may ask opus".into());
    let (args, read_only) = settings(&turn);
    let permissions = &read_only["permissions"];
    assert_eq!(permissions["allow"][0], "mcp(roundtable/ask)");
    assert!(
        !permissions["deny"].to_string().contains("mcp"),
        "deny wins"
    );
    assert!(permissions["deny"].to_string().contains("write_file(*)"));
    assert!(
        !args.concat().contains("TOKEN"),
        "never on the command line"
    );
    let (_, input) = super::super::command(Kind::Agy, &turn);
    let input = String::from_utf8(input).unwrap();
    assert!(
        input.find("may ask opus") < input.find("secret plan"),
        "{input}"
    );

    // Read-only: roundtable's server alone. The writer: the owner's own ones too.
    let user = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(user.path().join(CONFIG)).unwrap();
    let theirs = r#"{"mcpServers":{"memory":{"command":"m"}}}"#;
    std::fs::write(user.path().join(MCP_CONFIG), theirs).unwrap();
    let servers = |turn: &Turn| -> Vec<String> {
        let text = mcp_config(user.path(), turn)
            .unwrap()
            .unwrap_or("{}".into());
        let config: Value = serde_json::from_str(&text).unwrap();
        let servers = config["mcpServers"].as_object().cloned();
        servers.unwrap_or_default().keys().cloned().collect()
    };
    assert_eq!(servers(&turn), ["roundtable"]);
    turn.writable = true;
    assert_eq!(servers(&turn), ["memory", "roundtable"]);
    turn.ask = None;
    assert_eq!(servers(&turn), ["memory"]);
    turn.writable = false;
    assert_eq!(mcp_config(user.path(), &turn), Ok(None));
    turn.writable = true;
    std::fs::write(user.path().join(MCP_CONFIG), "{oops").unwrap();
    assert!(mcp_config(user.path(), &turn).is_err());
}

#[test]
fn the_login_is_linked_and_a_missing_one_is_said() {
    let (user, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let why = link_home(user.path(), home.path(), false).unwrap_err();
    assert!(why.contains("not logged in"), "{why}");
    for rel in LOGIN {
        std::fs::create_dir_all(user.path().join(rel).parent().unwrap()).unwrap();
        std::fs::write(user.path().join(rel), "login").unwrap();
    }
    // A copy agy left in place of a link is replaced.
    std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
    std::fs::write(home.path().join(LOGIN[0]), "copy").unwrap();
    for _ in 0..2 {
        link_home(user.path(), home.path(), false).unwrap();
        for rel in LOGIN {
            let at = std::fs::read_link(home.path().join(rel)).unwrap();
            assert_eq!(at, user.path().join(rel));
        }
    }
    assert!(!home.path().join(KEYCHAINS).exists(), "none to link");

    // The owner's config is there for a writer's turn only, and never touched by the cleanup.
    std::fs::create_dir_all(user.path().join(CONFIG).join("skills")).unwrap();
    for rel in [".gemini/config/hooks.json", RULES, MCP_CONFIG] {
        std::fs::write(user.path().join(rel), "mine").unwrap();
    }
    link_home(user.path(), home.path(), true).unwrap();
    let hooks = home.path().join(CONFIG).join("hooks.json");
    assert!(hooks.is_symlink() && home.path().join(RULES).is_symlink());
    assert!(home.path().join(CONFIG).join("skills").is_symlink());
    assert!(
        !home.path().join(MCP_CONFIG).exists(),
        "written by the caller"
    );
    link_home(user.path(), home.path(), false).unwrap();
    let left = std::fs::read_dir(home.path().join(CONFIG)).unwrap().count();
    assert!(left == 0 && !home.path().join(RULES).is_symlink());
    assert!(user.path().join(CONFIG).join("skills").is_dir());
    let kept = std::fs::read_to_string(user.path().join(CONFIG).join("hooks.json"));
    assert_eq!(kept.unwrap(), "mine");
}
