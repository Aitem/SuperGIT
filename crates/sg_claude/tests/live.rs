//! Talks to the real `claude` CLI (needs Claude Code installed and logged in,
//! spends a few cents). Run with: cargo test -p sg_claude -- --ignored

use futures::StreamExt as _;
use sg_claude::conversation::Reply;
use sg_claude::{
    ClaudeEvents as _, ClaudeProcess, Conversation, Decision, Item, PermissionMode, ProcessEvent,
    SpawnOptions, Status,
};

/// Switches modes on a live session without sending a turn (no model call).
#[test]
#[ignore]
fn auto_mode_switch_with_real_claude() {
    let dir = std::env::temp_dir().join(format!("sg_claude_mode_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let opts = SpawnOptions {
        cwd: dir.clone(),
        ..Default::default()
    };
    let (process, mut events) = ClaudeProcess::spawn(&opts).expect("spawn claude");
    let mut convo = Conversation::new();
    // Wait for the reply to `id`; the mode then is whatever the CLI echoed.
    let mut answer = |id: String| {
        futures::executor::block_on(async {
            while let Some(ev) = events.next().await {
                match ev {
                    ProcessEvent::Message(v) => {
                        if let Some(Reply::ControlResponse { request_id, error }) = convo.apply(&v)
                            && request_id == id
                        {
                            return error;
                        }
                    }
                    ProcessEvent::Stderr(_) => {}
                    ProcessEvent::Exited => panic!("claude exited early"),
                }
            }
            panic!("no reply to {id}")
        })
    };

    let auto = answer(process.set_permission_mode(PermissionMode::Auto).unwrap());
    assert_eq!(
        auto, None,
        "auto mode refused (unavailable for this account?)"
    );
    // Bypass can only be entered by a session launched for it.
    let bypass = answer(
        process
            .set_permission_mode(PermissionMode::BypassPermissions)
            .unwrap(),
    );
    assert!(bypass.is_some());
    let edits = answer(
        process
            .set_permission_mode(PermissionMode::AcceptEdits)
            .unwrap(),
    );
    assert_eq!(edits, None);
    process.kill();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
#[ignore]
fn permission_round_trip_with_real_claude() {
    let dir = std::env::temp_dir().join(format!("sg_claude_live_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let opts = SpawnOptions {
        cwd: dir.clone(),
        ..Default::default()
    };
    let (process, mut events) = ClaudeProcess::spawn(&opts).expect("spawn claude");
    let mut convo = Conversation::new();
    let prompt = "Create a file named note.txt containing the word ok using the Write tool, then reply with just: done";
    convo.push_user(prompt);
    process.send_user(prompt).unwrap();

    futures::executor::block_on(async {
        while let Some(ev) = events.next().await {
            match ev {
                ProcessEvent::Message(v) => {
                    if let Some(Reply::Unsupported {
                        request_id,
                        subtype,
                    }) = convo.apply(&v)
                    {
                        process
                            .control_error(&request_id, &format!("unsupported: {subtype}"))
                            .unwrap();
                    }
                    if let Some(p) = convo.pending_permission().cloned() {
                        process.allow(&p.request_id, &p.input, None).unwrap();
                        convo.resolve_permission(&p.request_id, Decision::Allowed);
                    }
                    if convo.status == Status::Idle {
                        break;
                    }
                }
                ProcessEvent::Stderr(_) => {}
                ProcessEvent::Exited => panic!("claude exited early"),
            }
        }
    });

    assert!(convo.session_id.is_some());
    assert!(
        convo
            .items
            .iter()
            .any(|i| matches!(i, Item::Permission(p) if p.tool_name == "Write"))
    );
    assert!(
        convo
            .items
            .iter()
            .any(|i| matches!(i, Item::Tool(t) if t.name == "Write" && t.result.is_some()))
    );
    assert!(convo.items.iter().any(|i| matches!(
        i,
        Item::TurnEnd {
            is_error: false,
            ..
        }
    )));
    assert_eq!(
        std::fs::read_to_string(dir.join("note.txt"))
            .unwrap()
            .trim(),
        "ok"
    );
    process.kill();
    std::fs::remove_dir_all(&dir).ok();
}

/// `AskUserQuestion` arrives as a question form; the answer reaches Claude.
#[test]
#[ignore]
fn ask_user_question_round_trip_with_real_claude() {
    use sg_claude::AgentProcess as _;
    use sg_claude::conversation::{Answers, InputResolution};

    let dir = std::env::temp_dir().join(format!("sg_claude_ask_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let opts = SpawnOptions {
        cwd: dir.clone(),
        permission_mode: Some(PermissionMode::Default),
        ..Default::default()
    };
    let (process, mut events) = ClaudeProcess::spawn(&opts).expect("spawn claude");
    let mut convo = Conversation::new();
    let prompt = "Use the AskUserQuestion tool exactly once to ask me which fruit I prefer, \
                  with the options Apple and Banana (single choice). After I answer, reply \
                  with only the name of the fruit I chose.";
    convo.push_user(prompt);
    process.send_user(prompt).unwrap();

    futures::executor::block_on(async {
        while let Some(ev) = events.next().await {
            match ev {
                ProcessEvent::Message(v) => {
                    if let Some(Reply::Unsupported {
                        request_id,
                        subtype,
                    }) = convo.apply(&v)
                    {
                        process
                            .control_error(&request_id, &format!("unsupported: {subtype}"))
                            .unwrap();
                    }
                    if let Some(form) = convo.pending_user_input().cloned() {
                        let question = &form.questions[0];
                        let banana = question
                            .options
                            .iter()
                            .find(|o| o.label.contains("Banana"))
                            .expect("a Banana option")
                            .label
                            .clone();
                        let answers = Answers::from([(question.id.clone(), vec![banana])]);
                        process.answer_questions(&form, &answers).unwrap();
                        convo.record_answers(&form.request_id, answers);
                    }
                    if let Some(p) = convo.pending_permission().cloned() {
                        process.deny(&p.request_id, "not in this test").unwrap();
                        convo.resolve_permission(&p.request_id, Decision::Denied);
                    }
                    if convo.status == Status::Idle {
                        break;
                    }
                }
                ProcessEvent::Stderr(_) => {}
                ProcessEvent::Exited => panic!("claude exited early"),
            }
        }
    });

    assert!(convo.items.iter().any(|i| matches!(
        i,
        Item::UserInput(form) if form.resolution == InputResolution::Answered
    )));
    let result = convo
        .items
        .iter()
        .find_map(|i| match i {
            Item::Tool(t) if t.name == "AskUserQuestion" => t.result.clone(),
            _ => None,
        })
        .expect("the AskUserQuestion result");
    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.contains("Banana"), "{}", result.text);
    let reply = convo
        .items
        .iter()
        .rev()
        .find_map(|i| match i {
            Item::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(reply.contains("Banana"), "reply: {reply}");
    process.kill();
    std::fs::remove_dir_all(&dir).ok();
}

/// The account and its plan's limits (`initialize` + `get_usage`): no model
/// call, costs nothing.
#[test]
#[ignore]
fn reads_the_limits_with_real_claude() {
    let started = std::time::Instant::now();
    let limits = sg_claude::limits::read(None, std::time::Duration::from_secs(20))
        .expect("claude says its limits");
    println!("{limits:#?} in {:?}", started.elapsed());
    assert!(limits.email.is_some(), "signed in with an account");
}

/// The models a session can use (`initialize`): no model call, costs nothing.
#[test]
#[ignore]
fn lists_the_models_with_real_claude() {
    let started = std::time::Instant::now();
    let models = sg_claude::models::list(
        None,
        &std::env::temp_dir(),
        std::time::Duration::from_secs(20),
    )
    .expect("claude lists its models");
    println!("{models:#?} in {:?}", started.elapsed());
    assert!(models.iter().any(|model| !model.older));
    assert!(models.iter().all(|model| !model.resolved.is_empty()));
}
