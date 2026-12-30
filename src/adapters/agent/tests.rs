use super::*;
use crate::domain::turn::is_model_failure;

fn parse_line(kind: Kind, line: &str) -> Vec<PEvent> {
    Parser::new(kind).line(line)
}

fn fixture(name: &str) -> Vec<PEvent> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let kind = if name.starts_with("claude") {
        Kind::Claude
    } else {
        Kind::Codex
    };
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .flat_map(|l| parse_line(kind, l))
        .collect()
}

fn text(events: &[PEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            PEvent::TextDelta(t) | PEvent::Message(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn claude_recorded_two_turns() {
    for name in ["claude-2.1.331-turn1.jsonl", "claude-2.1.331-turn2.jsonl"] {
        let events = fixture(name);
        assert_eq!(
            events[0],
            PEvent::Session("3b0307c1-8595-439b-8445-bb007bb56721".into()),
            "{name}: same session on resume"
        );
        assert_eq!(text(&events), "pong", "{name}");
        assert!(
            matches!(events.last(), Some(PEvent::Usage { output, cost_usd: Some(_), .. }) if *output > 0),
            "{name}: {events:?}"
        );
    }
}

#[test]
fn claude_2_1_332_recorded_two_turns() {
    for (name, reply) in [
        ("claude-2.1.332-turn1.jsonl", "one"),
        ("claude-2.1.332-turn2.jsonl", "two"),
    ] {
        let events = fixture(name);
        assert_eq!(
            events[0],
            PEvent::Session("ccc6fe82-bf9b-491f-83be-ead8a82a3004".into()),
            "{name}: same session on resume"
        );
        assert_eq!(text(&events).trim(), reply, "{name}");
        assert!(
            events.iter().any(|e| matches!(e, PEvent::Limits(_))),
            "{name}: plan limits in the stream"
        );
        assert!(
            matches!(events.last(), Some(PEvent::Usage { output, cost_usd: Some(_), .. }) if *output > 0),
            "{name}: {events:?}"
        );
    }
}

#[test]
fn codex_recorded_turn() {
    let events = fixture("codex-0.171.0-turn1.jsonl");
    assert_eq!(
        events[0],
        PEvent::Session("01a20d64-7861-72b3-a272-d782b7eac201".into())
    );
    assert_eq!(
        events[2],
        PEvent::Tool("/bin/zsh -lc 'cat CLAUDE.md'".into())
    );
    assert_eq!(
        text(&events),
        "I will read the ADRs first.1. **ADR 0004: [P1]** example finding."
    );
    assert_eq!(
        events.last(),
        Some(&PEvent::Usage {
            input: 118547,
            output: 1894,
            cost_usd: None,
            estimated: false
        })
    );
}

#[test]
fn claude_rate_limit_events_become_limits() {
    let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.5,"resetsAt":1795620000,"status":"allowed"}}}}"#;
    let [PEvent::Limits(l)] = &parse_line(Kind::Claude, line)[..] else {
        panic!("{:?}", parse_line(Kind::Claude, line))
    };
    assert_eq!(l.five_hour.unwrap().resets_at, 1795620000);
    // The recorded fixtures carry the event without data: nothing comes of it.
    assert!(parse_line(Kind::Claude, r#"{"type":"rate_limit_event"}"#).is_empty());
}

#[test]
fn the_file_is_read_backwards_in_bounded_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let filler = "x".repeat(100) + "\n";
    // The sample sits at the very start, far behind the end.
    std::fs::write(&file, format!("needle\n{}", filler.repeat(2_000))).unwrap();
    let seen = std::cell::RefCell::new(vec![]);
    let found = read_back(&file, 4096, |text| {
        seen.borrow_mut().push(text.len());
        text.lines().any(|l| l == "needle").then_some(())
    });
    assert_eq!(found, Some(()));
    let seen = seen.into_inner();
    assert!(seen.len() > 40, "many steps: {}", seen.len());
    assert!(seen.iter().all(|&n| n <= 4096 + 101), "bounded: {seen:?}");
    // Every complete line is seen exactly once.
    let lines = std::cell::Cell::new(0);
    read_back(&file, 4096, |text| {
        lines.set(lines.get() + text.lines().count());
        None::<()>
    });
    assert_eq!(lines.get(), 2_001);
    assert_eq!(read_tail(&file, |_| None::<()>), None);
    // A line far longer than a chunk arrives whole, exactly once.
    let long = format!("{}needle", "A".repeat(10_000));
    std::fs::write(&file, format!("first\n{long}\nlast\n")).unwrap();
    let wholes = std::cell::Cell::new(0);
    read_back(&file, 512, |text| {
        wholes.set(wholes.get() + text.lines().filter(|l| *l == long).count());
        assert!(
            text.lines().all(|l| !l.starts_with('A') || *l == long),
            "never cut"
        );
        None::<()>
    });
    assert_eq!(wholes.get(), 1);
}

#[test]
fn unknown_and_broken_lines_are_skipped() {
    assert!(parse_line(Kind::Claude, r#"{"type":"brand_new_event"}"#).is_empty());
    assert!(parse_line(Kind::Codex, "not json").is_empty());
}

#[test]
fn any_project_codex_config_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a/b");
    std::fs::create_dir_all(&nested).unwrap();
    assert_eq!(codex_project_config(&nested), None);
    std::fs::create_dir_all(dir.path().join("a/.codex")).unwrap();
    // No MCP key at all: still refused.
    std::fs::write(
        dir.path().join("a/.codex/config.toml"),
        "notify = [\"x\"]\n",
    )
    .unwrap();
    assert_eq!(
        codex_project_config(&nested),
        Some(dir.path().join("a/.codex/config.toml"))
    );
}

#[test]
fn codex_errors_surface() {
    assert_eq!(
        parse_line(Kind::Codex, r#"{"type":"error","message":"usage limit"}"#),
        [PEvent::Error("usage limit".into())]
    );
}

#[test]
fn commands_are_read_only_and_resume() {
    let turn = Turn {
        agy: None,
        cmd: "claude".into(),
        prompt: "hi".into(),
        session: Some("S1".into()),
        cwd: ".".into(),
        mirror: false,
        outside_repo: false,
        model: Some("m1".into()),
        writable: false,
        permission_mode: Some("acceptEdits".into()),
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec![],
    };
    let args = |kind| {
        let (cmd, _) = command(kind, &turn);
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let claude = args(Kind::Claude);
    assert!(claude.contains("--permission-mode plan --strict-mcp-config"));
    assert!(claude.ends_with("--resume S1 --model m1"));
    let codex = args(Kind::Codex);
    assert!(codex.starts_with("exec resume S1 --json --ignore-user-config"));
    assert!(codex.contains(r#"sandbox_mode="read-only""#));
    assert!(!codex.contains("--skip-git-repo-check"));
    assert!(codex.ends_with("-m m1 -"));
    assert!(
        !claude.contains("acceptEdits"),
        "a read-only turn ignores the writer's mode"
    );
}

#[test]
fn the_writer_turn_drops_read_only_flags_and_uses_its_mode() {
    let mut turn = Turn {
        agy: None,
        cmd: "claude".into(),
        prompt: "hi".into(),
        session: None,
        cwd: ".".into(),
        mirror: false,
        outside_repo: false,
        model: None,
        writable: true,
        permission_mode: Some("acceptEdits".into()),
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec![],
    };
    let args = |kind, turn: &Turn| {
        let (cmd, _) = command(kind, turn);
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let claude = args(Kind::Claude, &turn);
    assert!(
        claude.ends_with("--verbose --permission-mode acceptEdits --permission-prompt-tool stdio")
    );
    assert!(!claude.contains("plan") && !claude.contains("--setting-sources"));
    turn.permission_mode = Some("workspace-write".into());
    let codex = args(Kind::Codex, &turn);
    assert_eq!(codex, r#"exec --json -c sandbox_mode="workspace-write" -"#);
    turn.permission_mode = None;
    assert_eq!(
        args(Kind::Codex, &turn),
        r#"exec --json -c sandbox_mode="workspace-write" -"#,
        "unset never falls back to the user's own config"
    );
    // ADR 0018: unset means acceptEdits, and other requests come to roundtable.
    assert!(
        args(Kind::Claude, &turn)
            .ends_with("--permission-mode acceptEdits --permission-prompt-tool stdio")
    );
    // Codex's own reviewer, opt-in: before `resume`, never after it.
    turn.auto_review = true;
    turn.session = Some("T1".into());
    assert_eq!(
        args(Kind::Codex, &turn),
        r#"exec --approve-for-me resume T1 --json -c sandbox_mode="workspace-write" -"#
    );
    turn.writable = false;
    assert!(
        !args(Kind::Codex, &turn).contains("--approve-for-me"),
        "writer only"
    );
}

#[test]
fn codex_gets_the_ask_server_through_config_and_env_not_argv() {
    let mut turn = Turn {
        agy: None,
        cmd: "codex".into(),
        prompt: "hi".into(),
        session: None,
        cwd: ".".into(),
        mirror: false,
        outside_repo: false,
        model: None,
        writable: false,
        permission_mode: None,
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec![],
    };
    let (plain, _) = command(Kind::Codex, &turn);
    assert!(
        !plain
            .as_std()
            .get_args()
            .any(|a| a.to_string_lossy().contains("mcp_servers")),
        "no ask, no server"
    );
    turn.ask = Some(AskBridge {
        exe: "/bin/roundtable".into(),
        socket: "/data/ask.sock".into(),
        caller: "codex".into(),
        token: "T1".into(),
        config_file: "/data/mcp/turn.json".into(),
    });
    let (cmd, _) = command(Kind::Codex, &turn);
    let argv = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        argv.contains(r#"mcp_servers.roundtable.command="/bin/roundtable""#),
        "{argv}"
    );
    assert!(
        argv.contains(r#"mcp_servers.roundtable.args=["mcp"]"#),
        "{argv}"
    );
    assert!(
            argv.contains(r#"mcp_servers.roundtable.env_vars=["ROUNDTABLE_SOCKET","ROUNDTABLE_CALLER","ROUNDTABLE_TOKEN"]"#),
            "{argv}"
        );
    assert!(
        argv.contains(r#"mcp_servers.roundtable.tools.ask.approval_mode="approve""#),
        "{argv}"
    );
    assert!(
        !argv.contains("T1"),
        "the token never goes on a command line: {argv}"
    );
    let env: std::collections::HashMap<_, _> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(env.get("ROUNDTABLE_TOKEN").map(String::as_str), Some("T1"));
}

#[test]
fn a_caller_gets_only_the_roundtable_server_and_only_the_ask_tool() {
    let turn = Turn {
        agy: None,
        cmd: "claude".into(),
        prompt: "hi".into(),
        session: None,
        cwd: ".".into(),
        mirror: false,
        outside_repo: false,
        model: None,
        writable: false,
        permission_mode: None,
        ask: Some(AskBridge {
            exe: "/bin/roundtable".into(),
            socket: "/data/ask.sock".into(),
            caller: "claude".into(),
            token: "T1".into(),
            config_file: "/data/mcp/turn.json".into(),
        }),
        note: Some("you may ask \"codex\"\u{7f}\nnext".into()),
        auto_review: false,
        scrub_env: vec![],
    };
    let (cmd, _) = command(Kind::Claude, &turn);
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let config = &args[args.iter().position(|a| a == "--mcp-config").unwrap() + 1];
    assert_eq!(
        config, "/data/mcp/turn.json",
        "a path, never the token itself"
    );
    assert!(
        !args.iter().any(|a| a.contains("T1")),
        "no token on the command line"
    );
    let config: Value = serde_json::from_str(&turn.ask.as_ref().unwrap().claude_config()).unwrap();
    let servers = config["mcpServers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["roundtable"]);
    assert_eq!(servers["roundtable"]["args"][0], "mcp");
    assert_eq!(
        servers["roundtable"]["env"][crate::domain::ask::ENV_TOKEN],
        "T1"
    );
    assert!(
        args.contains(&"--strict-mcp-config".into()),
        "still read-only isolation"
    );
    let allowed = &args[args.iter().position(|a| a == "--allowedTools").unwrap() + 1];
    assert_eq!(allowed, "mcp__roundtable__ask");
    // Who it may ask, as a system note, never kept from a first snapshot (ADR 0039).
    let at = args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .unwrap();
    assert_eq!(args[at + 1], "you may ask \"codex\"\u{7f}\nnext");
    let at = args
        .iter()
        .position(|a| a == "--system-prompt-snapshot")
        .unwrap();
    assert_eq!(args[at + 1], "off");
    // Codex gets it as `developer_instructions`, a TOML string.
    let (cmd, _) = command(Kind::Codex, &turn);
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let note = args
        .iter()
        .find_map(|a| a.strip_prefix("developer_instructions="))
        .unwrap();
    let parsed: toml::Value = toml::from_str(&format!("v = {note}")).unwrap();
    assert_eq!(
        parsed["v"].as_str(),
        Some("you may ask \"codex\"\u{7f}\nnext")
    );
    // The writer keeps its own `developer_instructions`: its note leads the prompt instead.
    let writer = Turn {
        agy: None,
        writable: true,
        ..turn.clone()
    };
    let (cmd, input) = command(Kind::Codex, &writer);
    assert!(
        !cmd.as_std()
            .get_args()
            .any(|a| a.to_string_lossy().starts_with("developer_instructions="))
    );
    assert!(
        String::from_utf8(input)
            .unwrap()
            .starts_with("[roundtable note]\nyou may ask")
    );
    // No bridge, no note: it would describe a tool the turn lacks.
    let bare = Turn { ask: None, ..turn };
    let (cmd, _) = command(Kind::Claude, &bare);
    assert!(
        !cmd.as_std()
            .get_args()
            .any(|a| a == "--append-system-prompt")
    );
}

#[test]
fn recorded_approval_request_and_answer() {
    let recorded = include_str!("../../../tests/fixtures/claude-2.1.332-approval.txt");
    let line = |prefix: &str| {
        recorded
            .lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap()
            .to_string()
    };
    let [PEvent::Approval(request)] = &parse_line(Kind::Claude, &line("< "))[..] else {
        panic!("{:?}", parse_line(Kind::Claude, &line("< ")))
    };
    assert_eq!(request.tool, "Bash");
    assert_eq!(request.summary, "echo done > b.txt");
    // Unreadable (no tool name): answered, never left waiting.
    let odd = r#"{"type":"control_request","request_id":"Q","request":{"subtype":"can_use_tool","input":{}}}"#;
    assert_eq!(
        parse_line(Kind::Claude, odd),
        [PEvent::Unreadable("Q".into())]
    );
    // A long command is marked as shortened on the card.
    let long = format!(
        r#"{{"type":"control_request","request_id":"L","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{}"}}}}}}"#,
        "x".repeat(600)
    );
    let [PEvent::Approval(r)] = &parse_line(Kind::Claude, &long)[..] else {
        panic!()
    };
    // The adapter keeps the whole text; the loop cuts it after hiding keys.
    assert_eq!(r.summary.chars().count(), 600);
    assert!(
        card_text(&r.summary).contains("[truncated: 100 more characters"),
        "{}",
        card_text(&r.summary)
    );
    // A key crossing the cut is hidden before the cut, so no prefix of it shows.
    let key = format!("sk-{}", "S".repeat(20));
    let full = format!("{}{key}", "x".repeat(490));
    let mut value = serde_json::Value::String(full);
    crate::transcript::redact(&mut value, &[(key.clone(), "keyring:k".into())]);
    let shown = card_text(value.as_str().unwrap());
    assert!(!shown.contains("sk-"), "{shown}");
    assert_eq!(request.rule.as_deref(), Some("echo done *"));
    // Our answer is exactly what Claude accepted in the recording.
    let ours: Value = serde_json::from_str(&approval_response(
        &request.request_id,
        true,
        &request.input,
        "",
    ))
    .unwrap();
    let theirs: Value = serde_json::from_str(&line("> ")).unwrap();
    assert_eq!(ours, theirs);
    let deny: Value =
        serde_json::from_str(&approval_response("r1", false, &Value::Null, "no")).unwrap();
    assert_eq!(
        deny["response"]["response"],
        json!({"behavior": "deny", "message": "no"})
    );
}

#[test]
fn an_error_result_keeps_its_usage_and_says_it_failed() {
    let line = r#"{"type":"result","is_error":true,"result":"bad","usage":{"input_tokens":1,"output_tokens":2}}"#;
    assert_eq!(
        parse_line(Kind::Claude, line),
        [
            PEvent::Failed("bad".into()),
            PEvent::Usage {
                input: 1,
                output: 2,
                cost_usd: None,
                estimated: false
            }
        ]
    );
}

#[test]
fn a_model_error_is_told_from_a_transient_one() {
    assert!(is_model_failure(
        "There's an issue with the model: model not found"
    ));
    assert!(is_model_failure(
        "the model `gpt-x` does not exist or you have no access"
    ));
    assert!(!is_model_failure("request timed out"));
    assert!(!is_model_failure("network error: connection reset"));
    assert!(
        !is_model_failure("rate limit reached for model"),
        "a limit is not the model"
    );
}

#[test]
fn tool_input_keeps_its_code_with_real_newlines() {
    let edit = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/ui.rs","old_string":"let a = 1;\nlet b = 2;","new_string":"let a = 3;"}}]}}"#;
    let [PEvent::Tool(line)] = &parse_line(Kind::Claude, edit)[..] else {
        panic!()
    };
    assert_eq!(
        line,
        "Edit src/ui.rs\nold_string:\nlet a = 1;\nlet b = 2;\nnew_string: let a = 3;"
    );
}

#[test]
fn oversized_tool_input_is_omitted_not_cut() {
    let big = format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"Write","input":{{"content":"{}"}}}}]}}}}"#,
        "x".repeat(20_000)
    );
    let [PEvent::Tool(line)] = &parse_line(Kind::Claude, &big)[..] else {
        panic!()
    };
    assert!(
        line.starts_with("Write [") && line.contains("characters omitted"),
        "{line}"
    );
}

#[test]
fn finds_the_codex_session_file_by_thread_id() {
    let home = tempfile::tempdir().unwrap();
    let day = home.path().join("sessions/2026/11/25");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join("rollout-2026-11-25T19-41-33-01a2-abc.jsonl");
    std::fs::write(&file, "").unwrap();
    std::fs::write(day.join("rollout-2026-11-25T19-00-00-other.jsonl"), "").unwrap();
    assert_eq!(codex_session_file(home.path(), "01a2-abc"), Some(file));
    assert_eq!(codex_session_file(home.path(), "missing"), None);
}

#[test]
fn other_models_env_keys_are_removed_but_a_clis_own_login_stays() {
    let turn = Turn {
        agy: None,
        cmd: "claude".into(),
        prompt: "hi".into(),
        session: None,
        cwd: ".".into(),
        mirror: false,
        outside_repo: false,
        model: None,
        writable: false,
        permission_mode: None,
        ask: None,
        note: None,
        auto_review: false,
        scrub_env: vec!["OPENROUTER_KEY".into(), "OPENAI_API_KEY".into()],
    };
    let removed = |kind| {
        let (cmd, _) = command(kind, &turn);
        cmd.as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let claude = removed(Kind::Claude);
    assert!(claude.contains(&"OPENROUTER_KEY".into()) && claude.contains(&"OPENAI_API_KEY".into()));
    let codex = removed(Kind::Codex);
    assert!(codex.contains(&"OPENROUTER_KEY".into()));
    assert!(
        !codex.contains(&"OPENAI_API_KEY".into()),
        "Codex may log in with it"
    );
}

#[test]
fn every_tested_version_has_both_turn_fixtures_and_is_in_the_readme() {
    let readme = include_str!("../../../README.md");
    for kind in Kind::ALL {
        for version in kind.tested_versions() {
            // Its resumed turn was never recorded; every newer version needs both.
            let turns: &[u8] = match *version {
                "0.171.0" => &[1],
                _ => &[1, 2],
            };
            for turn in turns {
                let fixture = format!(
                    "{}/tests/fixtures/{}-{version}-turn{turn}.jsonl",
                    env!("CARGO_MANIFEST_DIR"),
                    kind.id()
                );
                assert!(std::path::Path::new(&fixture).exists(), "{fixture}");
            }
            assert!(readme.contains(version), "README lacks {version}");
        }
    }
}
