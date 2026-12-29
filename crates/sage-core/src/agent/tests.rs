use super::*;
use crate::anchors::anchor;
use crate::events::MemorySink;
use crate::provider::mock::{MockProvider, MockTurn, TurnFn};
use crate::state::test_session;
use crate::tools::StepStatus;
use serde_json::json;

struct Rig {
    agent: Agent,
    sink: Arc<MemorySink>,
}

fn rig(name: &str, cfg: AgentConfig, turns: Vec<TurnFn>) -> Rig {
    // The survey: these workspaces are small, and the tests say what the first message holds.
    let mut cfg = cfg;
    cfg.features.survey = cfg.features.survey && name == "agent-survey";
    let sess = test_session(name, cfg.features);
    std::fs::write(sess.ws.root.join("n.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let sink = Arc::new(MemorySink::default());
    let agent = Agent::new(
        Provider::Mock(MockProvider::new(turns)),
        sess,
        cfg,
        sink.clone(),
        Arc::new(Approvals::default()),
    );
    Rig { agent, sink }
}

fn fixed(t: MockTurn) -> TurnFn {
    Box::new(move |_| t.clone())
}

fn events(r: &Rig) -> Vec<EventKind> {
    r.sink.events.lock().unwrap().clone()
}

#[tokio::test]
async fn the_model_the_effort_and_the_autonomy_can_change_between_two_messages() {
    let mut cfg = AgentConfig::new("first");
    cfg.interactive = true;
    let mut r = rig(
        "agent-retune",
        cfg,
        vec![fixed(MockTurn::say("from the first"))],
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        r.agent.run("One.".into(), &cancel).await.summary,
        "from the first"
    );

    // What is already so is not a change.
    r.agent.retune(Retune::default());
    r.agent.retune(Retune {
        effort: Some(EffortPolicy::Ratchet(Effort::Low)),
        autonomy: Some(Autonomy::Auto),
        ..Default::default()
    });
    let second = Provider::Mock(MockProvider::new(vec![fixed(MockTurn::say(
        "from the second",
    ))]));
    r.agent.retune(Retune {
        provider: Some((second, "other".into(), "second".into())),
        effort: Some(EffortPolicy::Fixed(Effort::Max)),
        autonomy: Some(Autonomy::Ask),
        ..Default::default()
    });
    assert_eq!(
        r.agent.run("Two.".into(), &cancel).await.summary,
        "from the second"
    );

    // The second model is sent the whole conversation, and none of it is expected to be cached there.
    let sent = requests(&r);
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0][1].content.contains("One.")
            && sent[0][2].content == "from the first"
            && sent[0].last().unwrap().content == "Two.",
        "{:?}",
        sent[0]
    );
    let ev = events(&r);
    let verdicts: Vec<CacheVerdict> = ev
        .iter()
        .filter_map(|e| {
            if let EventKind::Cache { verdict, .. } = e {
                Some(*verdict)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(verdicts, vec![CacheVerdict::First, CacheVerdict::First]);
    assert_eq!(r.agent.stats.cache_misses + r.agent.stats.cache_busts, 0);

    // What changed is said once, after the message it came with, and holds from its first turn.
    let at = ev
        .iter()
        .position(|e| matches!(e, EventKind::User { text, .. } if text == "Two."))
        .unwrap();
    assert!(
        matches!(&ev[at + 1], EventKind::Settings { provider: Some(p), model: Some(m), effort: Some(e), autonomy: Some(a) } if p == "other" && m == "second" && e == "max" && a == "ask"),
        "{:?}",
        ev[at + 1]
    );
    assert_eq!(
        ev.iter()
            .filter(|e| matches!(e, EventKind::Settings { .. }))
            .count(),
        1
    );
    assert!(
        matches!(ev.iter().rfind(|e| matches!(e, EventKind::TurnStart { .. })), Some(EventKind::TurnStart { effort, .. }) if effort == "max")
    );

    // Files attached to a message go with that message alone, by path and in front of it.
    r.agent.retune(Retune {
        provider: Some((
            Provider::Mock(MockProvider::new(vec![
                fixed(MockTurn::say("read")),
                fixed(MockTurn::say("again")),
            ])),
            "other".into(),
            "third".into(),
        )),
        ..Default::default()
    });
    r.agent.attach(vec!["/tmp/notes.txt".into()]);
    r.agent.run("Three.".into(), &cancel).await;
    r.agent.run("Four.".into(), &cancel).await;
    let sent = requests(&r);
    assert!(
        sent[0]
            .last()
            .unwrap()
            .content
            .starts_with("<attached_files>\n/tmp/notes.txt\n</attached_files>")
            && sent[0].last().unwrap().content.ends_with("Three."),
        "{:?}",
        sent[0].last()
    );
    assert_eq!(sent[1].last().unwrap().content, "Four.");
    let attached: Vec<Vec<String>> = events(&r)
        .iter()
        .filter_map(|e| {
            if let EventKind::User { files, .. } = e {
                Some(files.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        attached,
        vec![vec![], vec![], vec!["/tmp/notes.txt".to_string()], vec![]]
    );
}

fn requests(r: &Rig) -> Vec<Vec<Message>> {
    match &*r.agent.provider {
        Provider::Mock(m) => m.requests.lock().unwrap().clone(),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_fix_takes_two_replies_and_the_prefix_stays_cached() {
    let cfg = AgentConfig::new("mock");
    let mut r = rig("agent-happy", cfg, vec![]);
    let root = r.agent.sess.ws.root.clone();
    let turns: Vec<TurnFn> = vec![
        fixed(MockTurn::calls(
            "look first",
            vec![
                ("read", json!({"path": "n.txt"})),
                (
                    "shell",
                    json!({"cmd": "grep -qx BETA n.txt", "expect": {"exit": "nonzero"}}),
                ),
            ],
        )),
        Box::new(move |_| {
            let text = std::fs::read_to_string(root.join("n.txt")).unwrap();
            let line = text.lines().nth(1).unwrap();
            MockTurn::calls(
                "fix, check, finish",
                vec![
                    (
                        "edit",
                        json!({"path": "n.txt", "range": anchor(2, line), "new": "BETA"}),
                    ),
                    (
                        "shell",
                        json!({"cmd": "grep -qx BETA n.txt && seq 1 40", "expect": {"exit": "0", "has": "40"}}),
                    ),
                    ("finish", json!({"summary": "upper-cased beta"})),
                ],
            )
        }),
    ];
    r.agent.provider = Arc::new(Provider::Mock(MockProvider::new(turns)));

    let out = r
        .agent
        .run(
            "Upper-case the second line of n.txt.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(out.status, FinishStatus::Done);
    assert!(out.verified);
    assert_eq!(
        out.evidence,
        "verified by `grep -qx BETA n.txt && seq 1 40`"
    );
    assert_eq!(
        std::fs::read_to_string(r.agent.sess.ws.root.join("n.txt")).unwrap(),
        "alpha\nBETA\ngamma\n"
    );
    assert_eq!(
        (
            r.agent.stats.turns,
            r.agent.stats.steps,
            r.agent.stats.surprises,
            r.agent.stats.predictions_held
        ),
        (2, 5, 0, 2)
    );

    let reqs = requests(&r);
    let first_user = &reqs[0][1].content;
    assert!(
        first_user.starts_with("<env>\ncwd: ")
            && first_user.ends_with("<task>\nUpper-case the second line of n.txt.\n</task>"),
        "{first_user}"
    );
    // The second request is the first plus appended messages, nothing rewritten.
    assert_eq!(&reqs[1][..reqs[0].len()], &reqs[0][..]);
    // Reasoning is replayed verbatim; the confirmed check came back as a receipt, not 40 lines.
    assert_eq!(reqs[1][2].reasoning.as_deref(), Some("look first"));
    let last_tools: Vec<&Message> = r
        .agent
        .ctx
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert!(
        last_tools[3]
            .content
            .contains("40 lines not shown, your prediction held"),
        "{}",
        last_tools[3].content
    );

    let ev = events(&r);
    let verdicts: Vec<(bool, CacheVerdict)> = ev
        .iter()
        .filter_map(|e| {
            if let EventKind::Cache {
                prefix_stable,
                verdict,
                ..
            } = e
            {
                Some((*prefix_stable, *verdict))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        verdicts,
        vec![(true, CacheVerdict::First), (true, CacheVerdict::Hit)]
    );
    assert!(matches!(
        ev.last(),
        Some(EventKind::Finish {
            status: FinishStatus::Done,
            verified: true,
            ..
        })
    ));
    assert!(ev.iter().any(|e| matches!(e, EventKind::Env { .. })));
    assert!(ev.iter().any(|e| matches!(
        e,
        EventKind::Delta {
            channel: Channel::Reasoning,
            ..
        }
    )));
}

#[tokio::test]
async fn a_wrong_fix_stops_the_script_and_the_next_reply_recovers() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![
                (
                    "edit",
                    json!({"path": "n.txt", "old": "beta", "new": "Beta"}),
                ),
                (
                    "shell",
                    json!({"cmd": "grep -qx BETA n.txt", "expect": {"exit": "0"}}),
                ),
                ("finish", json!({"summary": "done"})),
            ],
        )),
        fixed(MockTurn::calls(
            "",
            vec![
                (
                    "edit",
                    json!({"path": "n.txt", "old": "Beta", "new": "BETA"}),
                ),
                (
                    "shell",
                    json!({"cmd": "grep -qx BETA n.txt", "expect": {"exit": "0"}}),
                ),
                ("finish", json!({"summary": "done properly"})),
            ],
        )),
    ];
    let mut r = rig("agent-recover", AgentConfig::new("mock"), turns);
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.summary.as_str()),
        (FinishStatus::Done, "done properly")
    );
    assert_eq!(
        (
            r.agent.stats.turns,
            r.agent.stats.surprises,
            r.agent.stats.skipped
        ),
        (2, 1, 1)
    );
    let statuses: Vec<StepStatus> = events(&r)
        .iter()
        .filter_map(|e| {
            if let EventKind::StepEnd { status, .. } = e {
                Some(*status)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        statuses,
        vec![
            StepStatus::Ok,
            StepStatus::Surprise,
            StepStatus::Skipped,
            StepStatus::Ok,
            StepStatus::Ok,
            StepStatus::Ok
        ]
    );
}

#[tokio::test]
async fn a_question_ends_the_run_and_the_answer_is_the_next_message() {
    let ask = json!({"question": "Which language?", "options": [{"label": "Rust", "hint": "Recommended for performance"}, {"label": "Python", "hint": "Recommended to get it done quickly"}]});
    let turns = vec![
        // What comes after the question in the same reply is not run.
        fixed(MockTurn::calls(
            "",
            vec![
                ("ask", ask.clone()),
                (
                    "write",
                    json!({"path": "main.rs", "content": "fn main() {}\n"}),
                ),
            ],
        )),
        fixed(MockTurn::calls(
            "",
            vec![
                ("write", json!({"path": "main.py", "content": "print(1)\n"})),
                ("finish", json!({"summary": "done", "unverified": "a stub"})),
            ],
        )),
    ];
    let mut cfg = AgentConfig::new("mock");
    cfg.interactive = true;
    let mut r = rig("agent-ask", cfg, turns);
    let out = r
        .agent
        .run("make me a tool".into(), &CancellationToken::new())
        .await;
    assert_eq!(
        (out.status, out.summary.as_str(), r.agent.stats.turns),
        (FinishStatus::Yielded, "Which language?", 1)
    );
    let asked = events(&r).into_iter().find_map(|e| match e {
        EventKind::Question {
            question, choices, ..
        } => Some((question, choices)),
        _ => None,
    });
    let (question, choices) = asked.expect("the question is put to the user");
    assert_eq!(
        (question.as_str(), choices.len(), choices[0].hint.as_str()),
        ("Which language?", 2, "Recommended for performance")
    );
    assert!(!r.agent.sess.ws.root.join("main.rs").exists());
    let out = r
        .agent
        .run("Python".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Done);

    // With nobody there, the model is told to decide, and the run goes on.
    let turns = vec![fixed(MockTurn::calls("", vec![("ask", ask)])), finish()];
    let mut r = rig("agent-ask-alone", AgentConfig::new("mock"), turns);
    let out = r
        .agent
        .run("make me a tool".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Done);
    assert!(
        !events(&r)
            .iter()
            .any(|e| matches!(e, EventKind::Question { .. }))
    );
}

#[tokio::test]
async fn an_expected_negative_watch_needs_no_retry_or_extra_request() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![
                ("edit", json!({"path":"n.txt","old":"beta","new":"BETA"})),
                (
                    "shell",
                    json!({"cmd":"grep -qx beta n.txt","expect_exit":"1"}),
                ),
            ],
        )),
        fixed(MockTurn::calls(
            "",
            vec![("finish", json!({"summary":"done"}))],
        )),
    ];
    let mut r = rig("agent-watch-negative", AgentConfig::new("mock"), turns);
    let sess = &mut r.agent.sess;
    let expect = crate::guard::Expect::from_args(&json!({"expect_exit":"1"}));
    sess.watches.set(
        "no-beta",
        "grep -qx beta n.txt",
        sess.ws.cwd.clone(),
        expect,
    );
    let original = sess.watches.specs();
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Done, true),
        "{}",
        out.evidence
    );
    assert_eq!(r.agent.sess.watches.specs(), original);
    assert_eq!(requests(&r).len(), 2);
    assert_eq!(
        events(&r)
            .iter()
            .filter(|e| matches!(e, EventKind::Watch { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn prose_does_not_reuse_evidence_after_an_external_edit() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![
                ("edit", json!({"path":"n.txt","old":"beta","new":"BETA"})),
                (
                    "shell",
                    json!({"cmd":"grep -qx BETA n.txt","expect_exit":"0"}),
                ),
                ("finish", json!({"summary":"done"})),
            ],
        )),
        fixed(MockTurn::say("Reported.")),
    ];
    let mut cfg = AgentConfig::new("mock");
    cfg.interactive = true;
    let mut r = rig("agent-watch-prose", cfg, turns);
    let cancel = CancellationToken::new();
    let first = r.agent.run("fix".into(), &cancel).await;
    assert!(first.verified && requests(&r).len() == 1);
    std::fs::write(r.agent.sess.ws.root.join("n.txt"), "external\n").unwrap();
    let out = r.agent.run("report".into(), &cancel).await;
    assert_eq!((out.status, out.verified), (FinishStatus::Yielded, false));
    assert_eq!(requests(&r).len(), 2);
}

#[tokio::test]
async fn a_failing_watch_overrides_a_passing_spot_check_on_prose_exit() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![
                ("edit", json!({"path":"n.txt","old":"beta","new":"BETA"})),
                (
                    "shell",
                    json!({"cmd":"grep -qx BETA n.txt","expect_exit":"0"}),
                ),
            ],
        )),
        fixed(MockTurn::say("Done.")),
    ];
    let mut cfg = AgentConfig::new("mock");
    cfg.interactive = true;
    let mut r = rig("agent-watch-exit", cfg, turns);
    let sess = &mut r.agent.sess;
    sess.watches
        .set("check", "grep -qx beta n.txt", sess.ws.cwd.clone(), None);
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(out.status, FinishStatus::Yielded);
    assert_eq!(
        r.agent.sess.watches.items[0].state,
        crate::watches::WatchState::Fail
    );
    assert!(!out.verified, "{}", out.evidence);
    assert!(out.evidence.contains("watch") && out.evidence.contains("check"));
}

#[tokio::test]
async fn prose_with_unchecked_changes_gets_one_reminder_then_is_accepted_as_unverified() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![(
                "edit",
                json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
            )],
        )),
        fixed(MockTurn::say("All done.")),
        fixed(MockTurn::say("Really done.")),
    ];
    let mut r = rig("agent-nudge", AgentConfig::new("mock"), turns);
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!((out.status, out.verified), (FinishStatus::Yielded, false));
    assert_eq!(out.evidence, "not checked since the edit of n.txt");
    let nudges: Vec<&Message> = r
        .agent
        .ctx
        .messages
        .iter()
        .filter(|m| {
            m.role == Role::User
                && m.content
                    .starts_with("[harness] You replied without calling finish")
        })
        .collect();
    assert_eq!(nudges.len(), 1);
    // The lone edit also drew the reminder that the check and finish could have ridden along.
    let tool = r
        .agent
        .ctx
        .messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .unwrap();
    assert!(
        tool.content
            .contains("--- harness ---\nTip: send the check"),
        "{}",
        tool.content
    );

    // With a person watching, prose simply hands the turn back.
    let mut cfg = AgentConfig::new("mock");
    cfg.interactive = true;
    let mut r = rig(
        "agent-interactive",
        cfg,
        vec![
            fixed(MockTurn::calls(
                "",
                vec![("edit", json!({"path": "n.txt", "old": "beta", "new": "B"}))],
            )),
            fixed(MockTurn::say("Changed it. Want tests too?")),
        ],
    );
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, r.agent.stats.turns),
        (FinishStatus::Yielded, 2)
    );
}

#[tokio::test]
async fn unattended_a_plan_in_prose_or_a_reply_cut_off_is_not_taken_for_the_answer() {
    let plan = MockTurn::say("I'll start by reading the file.");
    let cut = MockTurn {
        finish: Some("length".into()),
        ..MockTurn::say("First I will")
    };
    let finish = MockTurn::calls("", vec![("finish", json!({"summary": "three lines"}))]);
    let mut r = rig(
        "agent-plan",
        AgentConfig::new("mock"),
        vec![fixed(plan), fixed(cut), fixed(finish)],
    );
    let out = r
        .agent
        .run(
            "How many lines has n.txt?".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.summary.as_str(), r.agent.stats.turns),
        (FinishStatus::Done, "three lines", 3)
    );
    let said: Vec<&str> = r
        .agent
        .ctx
        .messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(|m| m.content.as_str())
        .collect();
    assert!(
        said[1].starts_with("[harness] You replied without a tool call, and nobody is here")
            && said[2].starts_with("[harness] Your reply hit the output limit"),
        "{said:?}"
    );
}

#[tokio::test]
async fn a_call_cut_off_by_the_output_limit_is_never_executed() {
    let mut cut = MockTurn::calls(
        "",
        vec![
            ("shell", json!({"cmd": "echo first"})),
            ("write", json!({"path": "big.txt", "content": "half a fi"})),
        ],
    );
    cut.finish = Some("length".into());
    let mut r = rig(
        "agent-length",
        AgentConfig::new("mock"),
        vec![fixed(cut), finish()],
    );
    r.agent.run("write".into(), &CancellationToken::new()).await;
    assert!(!r.agent.sess.ws.root.join("big.txt").exists());
    let tools: Vec<&Message> = r
        .agent
        .ctx
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert!(tools[0].content.contains("first"));
    assert!(
        tools[1]
            .content
            .contains("hit the output limit in the middle of this call")
    );
}

#[tokio::test]
async fn stops_on_cancel_and_on_the_turn_limit() {
    let mut r = rig("agent-stop", AgentConfig::new("mock"), vec![]);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        r.agent.run("x".into(), &cancel).await.status,
        FinishStatus::Stopped
    );

    let mut cfg = AgentConfig::new("mock");
    cfg.max_turns = 4;
    let spin = || fixed(MockTurn::calls("", vec![("shell", json!({"cmd": "true"}))]));
    let mut r = rig(
        "agent-budget",
        cfg,
        vec![spin(), spin(), spin(), spin(), spin()],
    );
    let out = r.agent.run("x".into(), &CancellationToken::new()).await;
    assert_eq!((out.status, r.agent.stats.turns), (FinishStatus::Budget, 4));
    let notes: Vec<String> = events(&r)
        .iter()
        .filter_map(|e| {
            if let EventKind::Note { kind, text, .. } = e {
                (kind == "harness").then(|| text.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        notes,
        ["Half of the budget for this task is used.", LAST_REPLY_NOTE],
        "the last reply is announced once, before it"
    );
    assert!(
        requests(&r)[3]
            .last()
            .unwrap()
            .content
            .ends_with(&format!("\n--- harness ---\n{LAST_REPLY_NOTE}"))
    );
}

#[tokio::test]
async fn a_key_a_command_prints_never_reaches_the_model_or_the_log() {
    let key = "sk-test-SECRET-0123456789";
    let print = fixed(MockTurn::calls(
        "",
        vec![(
            "shell",
            json!({"cmd": format!("echo DEEPSEEK_API_KEY={key}")}),
        )],
    ));
    let done = fixed(MockTurn::calls(
        "",
        vec![(
            "finish",
            json!({"summary": "done", "unverified": "nothing to check"}),
        )],
    ));
    let mut cfg = AgentConfig::new("mock");
    cfg.max_turns = 5;
    let mut r = rig("agent-redact", cfg, vec![print, done]);
    r.agent.ctx.set_secrets(vec![key.to_string()]);
    r.agent.sess.secrets = vec![key.to_string()].into();
    r.agent.run("x".into(), &CancellationToken::new()).await;
    let sent = serde_json::to_string(&requests(&r)).unwrap();
    assert!(
        !sent.contains(key) && sent.contains("DEEPSEEK_API_KEY=[redacted]"),
        "{sent}"
    );
    let kept = serde_json::to_string(&r.agent.ctx.messages).unwrap();
    assert!(!kept.contains(key));
}

#[tokio::test]
async fn a_run_that_finished_is_given_no_advice_about_replies_it_will_not_have() {
    // A limit of three replies and `finish` in the second: the third would have been the last.
    let mut cfg = AgentConfig::new("mock");
    cfg.max_turns = 3;
    let look = fixed(MockTurn::calls(
        "",
        vec![("shell", json!({"cmd": "true", "expect_exit": "0"}))],
    ));
    let done = fixed(MockTurn::calls(
        "",
        vec![("finish", json!({"summary": "nothing needed changing"}))],
    ));
    let mut r = rig("agent-no-late-notes", cfg, vec![look, done]);
    let out = r.agent.run("x".into(), &CancellationToken::new()).await;
    assert_eq!((out.status, r.agent.stats.turns), (FinishStatus::Done, 2));
    let notes: Vec<String> = events(&r)
        .iter()
        .filter_map(|e| match e {
            EventKind::Note { kind, text, .. } if kind == "harness" => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(notes.is_empty(), "{notes:?}");
    let last = &r.agent.ctx.messages.last().unwrap().content;
    assert!(!last.contains("--- harness ---"), "{last}");
}

#[tokio::test]
async fn the_last_reply_of_the_budget_is_the_report_whatever_it_holds() {
    let edit = || {
        fixed(MockTurn::calls(
            "",
            vec![(
                "edit",
                json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
            )],
        ))
    };
    let two_replies = || {
        let mut cfg = AgentConfig::new("mock");
        cfg.max_turns = 2;
        cfg
    };

    // A check that fails in front of it: `finish` is heard all the same.
    let last = fixed(MockTurn::calls(
        "",
        vec![
            (
                "shell",
                json!({"cmd": "grep -qx GAMMA n.txt", "expect_exit": "0"}),
            ),
            ("finish", json!({"summary": "beta is done, gamma is not"})),
        ],
    ));
    let mut r = rig("agent-landing-failed", two_replies(), vec![edit(), last]);
    let out = r
        .agent
        .run(
            "Upper-case lines two and three of n.txt.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.verified, out.summary.as_str()),
        (FinishStatus::Done, false, "beta is done, gamma is not")
    );
    assert_eq!(
        out.evidence,
        "unverified: nothing was checked after the edit of n.txt before the budget ran out"
    );

    // Checked work is accepted as verified.
    let last = fixed(MockTurn::calls(
        "",
        vec![
            (
                "shell",
                json!({"cmd": "grep -qx BETA n.txt", "expect_exit": "0"}),
            ),
            ("finish", json!({"summary": "done"})),
        ],
    ));
    let mut r = rig("agent-landed", two_replies(), vec![edit(), last]);
    let out = r
        .agent
        .run(
            "Upper-case the second line of n.txt.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.verified, out.evidence.as_str()),
        (
            FinishStatus::Done,
            true,
            "verified by `grep -qx BETA n.txt`"
        )
    );

    // Prose is not answered with a reminder that there is no reply left to act on.
    let mut r = rig(
        "agent-landing-prose",
        two_replies(),
        vec![
            edit(),
            fixed(MockTurn::say("Line two is done; line three is not.")),
        ],
    );
    let out = r
        .agent
        .run(
            "Upper-case lines two and three of n.txt.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.verified, out.summary.as_str()),
        (
            FinishStatus::Yielded,
            false,
            "Line two is done; line three is not."
        )
    );
}

#[tokio::test]
async fn repeated_failures_draw_a_note_and_three_surprises_raise_the_effort() {
    let fail = || {
        fixed(MockTurn::calls(
            "",
            vec![(
                "shell",
                json!({"cmd": "grep -q nope n.txt", "expect": {"exit": "0"}}),
            )],
        ))
    };
    let mut r = rig(
        "agent-stall",
        AgentConfig::new("mock"),
        vec![fail(), fail(), fail(), fixed(MockTurn::say("giving up"))],
    );
    assert_eq!(r.agent.effort(), Effort::Low);
    r.agent.run("x".into(), &CancellationToken::new()).await;
    assert_eq!(r.agent.effort(), Effort::High);
    let ev = events(&r);
    assert!(
        ev.iter().any(
            |e| matches!(e, EventKind::Effort { from, to, .. } if from == "low" && to == "high")
        )
    );
    let notes: Vec<&str> = ev
        .iter()
        .filter_map(|e| {
            if let EventKind::Note { text, .. } = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("The same step has now failed twice")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("Three replies in a row"))
    );
    // The note reaches the model as a footer on the observation, not as a rewritten message.
    let tools: Vec<&Message> = r
        .agent
        .ctx
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert!(
        tools[1]
            .content
            .contains("\n--- harness ---\nThe same step has now failed twice"),
        "{}",
        tools[1].content
    );
}

#[tokio::test]
async fn a_background_job_costs_no_cache_restart_because_the_job_tool_is_always_offered() {
    let turns = vec![
        fixed(MockTurn::calls(
            "",
            vec![("shell", json!({"cmd": "sleep 30", "background": true}))],
        )),
        fixed(MockTurn::calls(
            "",
            vec![("job", json!({"id": "bg:1", "kill": true}))],
        )),
        fixed(MockTurn::calls(
            "",
            vec![(
                "finish",
                json!({"summary": "Started it and stopped it again."}),
            )],
        )),
    ];
    let mut r = rig("agent-jobs", AgentConfig::new("mock"), turns);
    r.agent
        .run(
            "start the server, then stop it".into(),
            &CancellationToken::new(),
        )
        .await;
    let cache: Vec<(bool, CacheVerdict)> = events(&r)
        .iter()
        .filter_map(|e| {
            if let EventKind::Cache {
                prefix_stable,
                verdict,
                ..
            } = e
            {
                Some((*prefix_stable, *verdict))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        cache,
        vec![
            (true, CacheVerdict::First),
            (true, CacheVerdict::Hit),
            (true, CacheVerdict::Hit)
        ]
    );
    assert_eq!(r.agent.stats.cache_busts, 0);
}

#[tokio::test]
async fn the_test_command_the_task_names_is_checked_before_the_first_turn() {
    let turns = || {
        vec![
            fixed(MockTurn::calls(
                "",
                vec![(
                    "edit",
                    json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
                )],
            )),
            fixed(MockTurn::calls(
                "",
                vec![("finish", json!({"summary": "upper-cased beta"}))],
            )),
        ]
    };
    let check = "grep -qx BETA n.txt && echo PASS || { echo 'FAIL: no BETA line'; exit 1; }\n";
    let task = "`sh check.sh` fails. Upper-case the second line of n.txt.";

    let mut r = rig("agent-preflight", AgentConfig::new("mock"), turns());
    std::fs::write(r.agent.sess.ws.root.join("check.sh"), check).unwrap();
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified, out.evidence.as_str()),
        (FinishStatus::Done, true, "verified by watch tests")
    );
    assert_eq!(
        r.agent.stats.turns, 2,
        "no turn was spent on running the check"
    );
    // The model starts from the failing output, and its edit alone comes back with the verdict.
    let first = &requests(&r)[0][1].content;
    assert!(first.contains("\n\n<tests>\nwatch tests: FAIL (expected exit 0, got exit 1)\nFAIL: no BETA line\n</tests>\nThe harness ran the test command"), "{first}");
    assert!(first.starts_with("<env>\ncwd: ") && first.ends_with("</task>"));
    let tool = r
        .agent
        .ctx
        .messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .unwrap();
    assert!(
        tool.content
            .contains("--- harness ---\nwatch tests: FAIL → PASS · PASS\nTip: every check passes"),
        "{}",
        tool.content
    );

    // Where every command waits for approval, none is run unasked.
    let mut cfg = AgentConfig::new("mock");
    cfg.autonomy = Autonomy::Ask;
    let mut r = rig("agent-preflight-ask", cfg, turns());
    std::fs::write(r.agent.sess.ws.root.join("check.sh"), check).unwrap();
    r.agent.run(task.into(), &CancellationToken::new()).await;
    assert!(!requests(&r)[0][1].content.contains("<tests>"));
}

#[tokio::test]
async fn the_files_the_task_names_are_in_the_first_message_and_can_be_edited_at_once() {
    let (a1, a2, a3) = (anchor(1, "alpha"), anchor(2, "beta"), anchor(3, "gamma"));
    let task = "Upper-case the second line of `n.txt`.";
    let fix = || {
        fixed(MockTurn::calls(
            "",
            vec![
                (
                    "edit",
                    json!({"path": "n.txt", "range": anchor(2, "beta"), "new": "BETA"}),
                ),
                (
                    "shell",
                    json!({"cmd": "grep -qx BETA n.txt", "expect_exit": "0"}),
                ),
                ("finish", json!({"summary": "upper-cased beta"})),
            ],
        ))
    };
    let read = || {
        fixed(MockTurn::calls(
            "",
            vec![("read", json!({"path": "n.txt"}))],
        ))
    };
    let first_result = |r: &Rig| {
        r.agent
            .ctx
            .messages
            .iter()
            .find(|m| m.role == Role::Tool)
            .unwrap()
            .content
            .clone()
    };

    let mut r = rig("agent-attach", AgentConfig::new("mock"), vec![fix()]);
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified, r.agent.stats.turns),
        (FinishStatus::Done, true, 1),
        "nothing had to be read first"
    );
    assert_eq!(
        std::fs::read_to_string(r.agent.sess.ws.root.join("n.txt")).unwrap(),
        "alpha\nBETA\ngamma\n"
    );
    // The file is there as `read` prints it, between the environment and the task.
    let first = &requests(&r)[0][1].content;
    let files = format!(
        "\n</env>\n\nBudget: 80 replies. It counts replies, not tool calls: read everything you need in one reply, and send the edits, their check and `finish` together.\n\n<files>\nn.txt · 3 lines\n{a1}|alpha\n{a2}|beta\n{a3}|gamma\n</files>\nThis is `read` output for the file the task names. It is already read and can be edited directly: do not read it first.\n\n<task>\n{task}\n</task>"
    );
    assert!(
        first.starts_with("<env>\ncwd: ") && first.ends_with(&files),
        "{first}"
    );
    let ev = events(&r);
    assert!(ev.iter().any(|e| matches!(e, EventKind::Note { turn: 0, kind, text } if kind == "attach" && text == "attached n.txt (3 lines)")));
    let tools: Vec<String> = ev
        .iter()
        .filter_map(|e| {
            if let EventKind::StepEnd { tool, .. } = e {
                Some(tool.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(tools, ["edit", "shell", "finish"]);

    // A model that asks for the file all the same is told that it has it.
    let mut r = rig(
        "agent-attach-reread",
        AgentConfig::new("mock"),
        vec![read(), fixed(MockTurn::say("ok"))],
    );
    r.agent.run(task.into(), &CancellationToken::new()).await;
    assert!(
        first_result(&r).starts_with(
            "[unchanged] n.txt lines 1-3 are already in your context (shown in the first message)"
        ),
        "{}",
        first_result(&r)
    );

    // Switched off, the first message is what it used to be and the file has to be asked for.
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("attach").unwrap();
    let mut r = rig("agent-no-attach", cfg, vec![read(), fix()]);
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!((out.status, r.agent.stats.turns), (FinishStatus::Done, 2));
    let env = events(&r)
        .iter()
        .find_map(|e| {
            if let EventKind::Env { text } = e {
                Some(text.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(
        requests(&r)[0][1].content,
        format!(
            "{env}\n\nBudget: 80 replies. It counts replies, not tool calls: read everything you need in one reply, and send the edits, their check and `finish` together.\n\n<task>\n{task}\n</task>"
        )
    );
    assert!(
        first_result(&r).starts_with("n.txt · 3 lines\n"),
        "{}",
        first_result(&r)
    );
    assert!(
        !events(&r)
            .iter()
            .any(|e| matches!(e, EventKind::Note { kind, .. } if kind == "attach"))
    );
}

#[tokio::test]
async fn an_attached_file_and_the_failing_output_do_not_repeat_each_other() {
    let turns = || {
        vec![fixed(MockTurn::calls(
            "",
            vec![
                (
                    "edit",
                    json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
                ),
                ("finish", json!({"summary": "upper-cased beta"})),
            ],
        ))]
    };
    // The check points at the line that is wrong, and at one in a file the task does not name.
    let check = "grep -qx BETA n.txt && echo PASS || { echo 'n.txt:2: expected BETA'; echo 'see rules.txt:1'; exit 1; }\n";
    let task = "`sh check.sh` fails. Upper-case the second line of `n.txt`.";
    let beta = format!("{}|beta", anchor(2, "beta"));
    let prepare = |r: &Rig| {
        std::fs::write(r.agent.sess.ws.root.join("check.sh"), check).unwrap();
        std::fs::write(
            r.agent.sess.ws.root.join("rules.txt"),
            "second line in capitals\n",
        )
        .unwrap();
    };

    let mut r = rig("agent-attach-preflight", AgentConfig::new("mock"), turns());
    prepare(&r);
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.evidence.as_str(), r.agent.stats.turns),
        (FinishStatus::Done, "verified by watch tests", 1),
        "the fix and `finish` in the first reply"
    );
    // The named file comes whole; of what the output points at, only the other file is added.
    let first = &requests(&r)[0][1].content;
    let (files, tests) = (first.find("\n\n<files>\nn.txt · 3 lines\n").expect("attached"), first.find("\n\n<tests>\nwatch tests: FAIL (expected exit 0, got exit 1)\nn.txt:2: expected BETA\n").expect("checked"));
    assert!(files < tests && first.ends_with("</task>"), "{first}");
    assert_eq!(first.matches(&beta).count(), 1, "{first}");
    assert!(first.contains(&format!("\n--- where (current file content; anchors work in edit) ---\nrules.txt\n> {}|second line in capitals\n</tests>\n", anchor(1, "second line in capitals"))), "{first}");

    // Without the attachment the lines come once as well, with the failing output.
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("attach").unwrap();
    let mut r = rig("agent-preflight-alone", cfg, turns());
    prepare(&r);
    r.agent.run(task.into(), &CancellationToken::new()).await;
    let first = &requests(&r)[0][1].content;
    assert!(
        !first.contains("<files>")
            && first.contains(&format!(
                "\nn.txt\n  {}|alpha\n> {beta}\n",
                anchor(1, "alpha")
            )),
        "{first}"
    );
    assert_eq!(first.matches(&beta).count(), 1, "{first}");
}

#[tokio::test]
async fn a_traceback_reaches_the_model_without_the_workspace_path_and_with_its_source_lines() {
    let trace = "echo 'Traceback (most recent call last):'; echo \"  File \\\"$PWD/calc.py\\\", line 12, in f\"; echo ZeroDivisionError; exit 1";
    let turns = || {
        vec![
            fixed(MockTurn::calls(
                "",
                vec![("shell", json!({"cmd": trace, "expect_exit": "0"}))],
            )),
            fixed(MockTurn::say("I see.")),
        ]
    };
    let body: String = (1..=30).map(|i| format!("line_{i} = {i}\n")).collect();
    let target = format!("\n> {}|line_12 = 12\n", anchor(12, "line_12 = 12"));
    // What the model was sent for the step, in the request that followed it.
    let observed = |r: &Rig| requests(r)[1].last().unwrap().content.clone();

    let mut r = rig("agent-short-paths", AgentConfig::new("mock"), turns());
    let root = r.agent.sess.ws.root.display().to_string();
    std::fs::write(r.agent.sess.ws.root.join("calc.py"), &body).unwrap();
    r.agent
        .run("Run it.".into(), &CancellationToken::new())
        .await;
    let seen = observed(&r);
    assert!(
        seen.starts_with("[SURPRISE] expected exit 0, got exit 1 · "),
        "{seen}"
    );
    assert!(seen.contains("\nTraceback (most recent call last):\n  File \"calc.py\", line 12, in f\nZeroDivisionError\n--- where (current file content; anchors work in edit) ---\ncalc.py\n") && seen.contains(&target), "{seen}");
    assert!(!seen.contains(&root), "{seen}");
    // What is kept on disk is what the command printed.
    let kept = std::fs::read_to_string(r.agent.sess.spill_path("out:1").unwrap()).unwrap();
    assert!(
        kept.contains(&format!("  File \"{root}/calc.py\", line 12, in f")),
        "{kept}"
    );

    // Switched off, the path is there in full, and the lines are found all the same.
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("short-paths").unwrap();
    let mut r = rig("agent-long-paths", cfg, turns());
    let root = r.agent.sess.ws.root.display().to_string();
    std::fs::write(r.agent.sess.ws.root.join("calc.py"), &body).unwrap();
    r.agent
        .run("Run it.".into(), &CancellationToken::new())
        .await;
    let seen = observed(&r);
    assert!(
        seen.contains(&format!("\n  File \"{root}/calc.py\", line 12, in f\n"))
            && seen.contains(&target),
        "{seen}"
    );
}

#[tokio::test]
async fn classic_mode_is_a_plain_loop_and_handles_prose_and_edit_errors_cleanly() {
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::classic();
    let turns = vec![
        fixed(MockTurn::say("Let me read and update n.txt first.")),
        fixed(MockTurn::calls(
            "",
            vec![
                ("read", json!({"path": "n.txt"})),
                (
                    "edit",
                    json!({"path": "n.txt", "old": "beta extra", "new": "BETA"}),
                ),
            ],
        )),
        fixed(MockTurn::calls(
            "",
            vec![
                (
                    "edit",
                    json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
                ),
                (
                    "write",
                    json!({"path": "n.txt", "content": "alpha\nBETA\nGAMMA\n"}),
                ),
                ("finish", json!({"summary": "done"})),
            ],
        )),
    ];
    let mut r = rig("agent-classic", cfg, turns);
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified, r.agent.stats.turns),
        (FinishStatus::Done, false, 3)
    );
    assert_eq!(
        std::fs::read_to_string(r.agent.sess.ws.root.join("n.txt")).unwrap(),
        "alpha\nBETA\nGAMMA\n"
    );
    let reqs = requests(&r);
    assert_eq!(reqs[0][0].content, prompt::SYSTEM_CLASSIC);
    let root = r.agent.sess.ws.root.display().to_string();
    assert_eq!(
        reqs[0][1].content,
        format!("cwd: {root}\n\n<task>\nfix\n</task>"),
        "no environment snapshot in the baseline, only where it works"
    );
    // Turn 1 prose plan was nudged back to work instead of ending the unattended run early.
    assert!(
        reqs[1]
            .last()
            .unwrap()
            .content
            .starts_with("[harness] You replied without a tool call, and nobody is here")
    );
    // Turn 2 failed `old` match gave plain line numbers rather than non-existent anchor advice.
    let edit_err = reqs[2]
        .iter()
        .rev()
        .find(|m| m.role == Role::Tool)
        .unwrap()
        .content
        .clone();
    assert!(
        edit_err.contains("Copy the current text exactly.") && !edit_err.contains("anchors"),
        "{edit_err}"
    );
}

#[test]
fn effort_policy_parses() {
    assert_eq!(
        EffortPolicy::parse("ratchet"),
        Some(EffortPolicy::Ratchet(Effort::Low))
    );
    assert_eq!(
        EffortPolicy::parse("ratchet-high"),
        Some(EffortPolicy::Ratchet(Effort::High))
    );
    assert_eq!(
        EffortPolicy::parse("MAX"),
        Some(EffortPolicy::Fixed(Effort::Max))
    );
    assert_eq!(EffortPolicy::parse("fast"), None);
    assert_eq!(EffortPolicy::Ratchet(Effort::Low).label(), "ratchet-low");
}

#[test]
fn a_reply_that_only_reasoned_costs_a_level_but_thinking_is_not_switched_off_at_the_first() {
    assert_eq!(
        (
            less_thinking(Effort::Max, 1),
            less_thinking(Effort::High, 1),
            less_thinking(Effort::High, 2)
        ),
        (Some(Effort::High), Some(Effort::Low), Some(Effort::Low))
    );
    // Where the ratchet starts, the first one changes nothing; the second switches thinking off.
    assert_eq!(
        (
            less_thinking(Effort::Low, 1),
            less_thinking(Effort::Low, 2),
            less_thinking(Effort::Off, 3)
        ),
        (None, Some(Effort::Off), None)
    );
}

fn shapes(r: &Rig) -> Vec<crate::provider::mock::Shape> {
    match &*r.agent.provider {
        Provider::Mock(m) => m.shapes.lock().unwrap().clone(),
        _ => unreachable!(),
    }
}

/// A reply that edits a line of n.txt, checks it and finishes.
fn upper(old: &str, new: &str) -> TurnFn {
    fixed(MockTurn::calls(
        "",
        vec![
            ("edit", json!({"path": "n.txt", "old": old, "new": new})),
            (
                "shell",
                json!({"cmd": format!("grep -qx {new} n.txt"), "expect_exit": "0"}),
            ),
            ("finish", json!({"summary": format!("{new} done")})),
        ],
    ))
}

fn finish() -> TurnFn {
    fixed(MockTurn::calls(
        "",
        vec![("finish", json!({"summary": "done"}))],
    ))
}

fn with_goal(r: &mut Rig, text: &str) {
    r.agent.retune(Retune {
        goal: Some(text.into()),
        ..Default::default()
    });
}

fn goal_events(r: &Rig) -> Vec<(GoalState, String, String)> {
    events(r)
        .into_iter()
        .filter_map(|e| {
            if let EventKind::Goal {
                state,
                text,
                detail,
            } = e
            {
                Some((state, text, detail))
            } else {
                None
            }
        })
        .collect()
}

const TASK: &str = "Upper-case lines two and three of n.txt.";

#[tokio::test]
async fn a_goal_that_is_not_met_sends_the_model_back_until_a_check_says_it_is() {
    let turns = vec![
        upper("beta", "BETA"),
        fixed(MockTurn::say("NOT MET\nGamma is still lower case.")),
        upper("gamma", "GAMMA"),
        fixed(MockTurn::say(
            "**MET**\nBoth lines are upper case and checked.",
        )),
    ];
    let mut r = rig("agent-goal", AgentConfig::new("mock"), turns);
    with_goal(&mut r, "lines two and three of n.txt are upper case");
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (
            out.status,
            out.verified,
            r.agent.stats.turns,
            r.agent.stats.goal_checks
        ),
        (FinishStatus::Done, true, 2, 2)
    );
    assert_eq!(out.summary, "GAMMA done");
    assert!(out.evidence.ends_with("; goal met"), "{}", out.evidence);
    assert_eq!(
        r.agent.goal(),
        Some(&Goal {
            text: "lines two and three of n.txt are upper case".into(),
            met: true
        })
    );

    let sent = requests(&r);
    assert_eq!(sent.len(), 4, "two replies of the model and two checks");
    // The check is shown the goal, what the model said and what the harness knows; not the conversation.
    assert_eq!(sent[1].len(), 2);
    let shown = &sent[1][1].content;
    assert!(
        shown.contains("<goal>\nlines two and three of n.txt are upper case\n</goal>")
            && shown.contains("<worker_summary>\nBETA done\n</worker_summary>"),
        "{shown}"
    );
    assert!(
        shown.contains("verified by `grep -qx BETA n.txt`")
            && shown.contains("Files you changed with edit or write: n.txt"),
        "{shown}"
    );
    assert!(!shown.contains("<env>") && !shown.contains(TASK), "{shown}");
    // The model is sent back with the reasons, as the harness speaking.
    assert_eq!(
        sent[2].last().unwrap().content,
        "[harness] The session goal is not met yet: Gamma is still lower case.\nCarry on until it holds, then call `finish` again."
    );
    // No tools, the least thinking and a small cap for the check; the work has its tools and its effort.
    let shapes = shapes(&r);
    assert_eq!(
        (shapes[1].effort, shapes[1].tools, shapes[1].max_tokens),
        (Effort::Off, 0, goal::MAX_TOKENS)
    );
    assert!(shapes[0].tools > 0 && shapes[0].effort == Effort::Low && shapes[2].tools > 0);

    let goals = goal_events(&r);
    assert_eq!(
        goals.iter().map(|(state, ..)| *state).collect::<Vec<_>>(),
        [GoalState::Set, GoalState::NotMet, GoalState::Met]
    );
    assert_eq!(goals[1].2, "Gamma is still lower case.");
    // What the checks cost is in the session's figures.
    let replied: u64 = events(&r)
        .iter()
        .filter_map(|e| {
            if let EventKind::Model { usage, .. } = e {
                Some(usage.output)
            } else {
                None
            }
        })
        .sum();
    assert!(
        r.agent.stats.output_tokens > replied,
        "{} against {replied}",
        r.agent.stats.output_tokens
    );

    // A goal that is met no longer gates what comes after it.
    r.agent.provider = Arc::new(Provider::Mock(MockProvider::new(vec![finish()])));
    let out = r
        .agent
        .run("Is it done?".into(), &CancellationToken::new())
        .await;
    assert_eq!(
        (out.status, r.agent.stats.goal_checks, requests(&r).len()),
        (FinishStatus::Done, 2, 1)
    );
}

#[tokio::test]
async fn without_a_goal_nothing_is_asked_at_the_end() {
    let mut r = rig(
        "agent-no-goal",
        AgentConfig::new("mock"),
        vec![upper("beta", "BETA"), fixed(MockTurn::say("NOT MET"))],
    );
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, requests(&r).len(), r.agent.stats.goal_checks),
        (FinishStatus::Done, 1, 0)
    );
    assert!(goal_events(&r).is_empty() && !out.evidence.contains("goal"));
}

#[tokio::test]
async fn the_goal_is_checked_three_times_at_most_per_message_and_then_stays_unmet() {
    let no = || fixed(MockTurn::say("NOT MET\nStill nothing about gamma."));
    let turns = vec![
        upper("beta", "BETA"),
        no(),
        finish(),
        no(),
        finish(),
        no(),
        finish(),
        fixed(MockTurn::say("MET\nNow it is.")),
    ];
    let mut r = rig("agent-goal-cap", AgentConfig::new("mock"), turns);
    with_goal(&mut r, "gamma is upper case too");
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    // The run ends as any other would, and says that the goal did not hold.
    assert_eq!(
        (
            out.status,
            r.agent.stats.turns,
            r.agent.stats.goal_checks,
            requests(&r).len()
        ),
        (FinishStatus::Incomplete, 3, 3, 6)
    );
    assert!(
        out.evidence
            .ends_with("; goal not met after 3 checks: Still nothing about gamma."),
        "{}",
        out.evidence
    );
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
    assert_eq!(
        goal_events(&r)
            .iter()
            .filter(|(state, ..)| *state == GoalState::NotMet)
            .count(),
        3
    );
    // The goal stays: the next message is checked, with three checks of its own.
    let out = r
        .agent
        .run("Go on.".into(), &CancellationToken::new())
        .await;
    assert!(
        out.evidence.ends_with("; goal met") && r.agent.goal().is_some_and(|g| g.met),
        "{}",
        out.evidence
    );
    assert_eq!(r.agent.stats.goal_checks, 4);
}

#[tokio::test]
async fn a_check_that_fails_or_cannot_be_read_leaves_the_run_incomplete() {
    for (name, answer) in [
        (
            "agent-goal-fails",
            MockTurn::fail(ProviderError::Network("connection reset".into())),
        ),
        ("agent-goal-unreadable", MockTurn::say("Looks fine to me.")),
    ] {
        let mut r = rig(
            name,
            AgentConfig::new("mock"),
            vec![upper("beta", "BETA"), fixed(answer)],
        );
        with_goal(&mut r, "beta is upper case");
        let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
        assert_eq!(
            (
                out.status,
                out.verified,
                r.agent.stats.turns,
                requests(&r).len()
            ),
            (FinishStatus::Incomplete, false, 1, 2),
            "{name}"
        );
        assert!(
            out.evidence.contains("; goal could not be checked: "),
            "{name}: {}",
            out.evidence
        );
        assert_eq!(
            r.agent.goal().map(|g| g.met),
            Some(false),
            "{name}: the goal stays"
        );
        assert!(
            matches!(goal_events(&r).last(), Some((GoalState::Unchecked, text, why)) if text == "beta is upper case" && !why.is_empty()),
            "{name}"
        );
        assert!(matches!(
            events(&r).last(),
            Some(EventKind::Finish {
                status: FinishStatus::Incomplete,
                ..
            })
        ));
    }
}

#[tokio::test]
async fn stale_goal_review_does_not_certify_the_new_file() {
    let mut r = rig("agent-stale-goal", AgentConfig::new("mock"), vec![]);
    let path = r.agent.sess.ws.root.join("n.txt");
    let change: TurnFn = Box::new(move |_| {
        std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
        MockTurn::say("MET\nIt passed when checked.")
    });
    r.agent.provider = Arc::new(Provider::Mock(MockProvider::new(vec![
        upper("beta", "BETA"),
        change,
    ])));
    with_goal(&mut r, "beta is upper case");
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Incomplete, false)
    );
    assert!(
        out.evidence.contains("workspace changed"),
        "{}",
        out.evidence
    );
    assert!(!out.evidence.contains("verified by"), "{}", out.evidence);
    assert!(!r.agent.sess.evidence.fresh());
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
    assert!(matches!(
        goal_events(&r).last(),
        Some((GoalState::Unchecked, ..))
    ));
    assert_eq!(r.agent.stats.requests, 2);
}

#[tokio::test]
async fn truncated_goal_verdict_stays_unchecked_and_usage_is_kept() {
    let mut r = rig(
        "agent-truncated-goal",
        AgentConfig::new("mock"),
        vec![
            upper("beta", "BETA"),
            fixed(MockTurn {
                finish: Some("length".into()),
                ..MockTurn::say("MET")
            }),
        ],
    );
    with_goal(&mut r, "beta is upper case");
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Incomplete, false)
    );
    assert!(out.evidence.contains("cut off"), "{}", out.evidence);
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
    assert_eq!(r.agent.stats.requests, 2);
    let worker_tokens: u64 = events(&r)
        .iter()
        .filter_map(|e| match e {
            EventKind::Model { usage, .. } => Some(usage.output),
            _ => None,
        })
        .sum();
    assert!(r.agent.stats.output_tokens > worker_tokens);
}

#[tokio::test]
async fn goal_judge_receives_the_full_condition_and_explicit_limitations() {
    let mut r = rig(
        "agent-full-goal",
        AgentConfig::new("mock"),
        vec![
            fixed(MockTurn::calls(
                "",
                vec![(
                    "finish",
                    json!({"summary":"partial", "unverified":"The integration is offline"}),
                )],
            )),
            fixed(MockTurn::say("NOT MET\nOffline.")),
        ],
    );
    let condition = format!(
        "{} Check the integration too.",
        "Test all cases. ".repeat(150)
    );
    with_goal(&mut r, &condition);
    r.agent.cfg.max_turns = 1;
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    let material = &requests(&r)[1][1].content;
    assert!(material.contains(&condition));
    assert!(
        material.contains("unverified: The integration is offline"),
        "{material}"
    );
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Incomplete, false)
    );
}

#[tokio::test]
async fn an_oversized_goal_does_not_spend_a_request_judging_an_excerpt() {
    let mut cfg = AgentConfig::new("mock");
    cfg.context_limit = 12_000;
    let mut r = rig(
        "agent-oversized-goal",
        cfg,
        vec![finish(), fixed(MockTurn::say("MET"))],
    );
    with_goal(&mut r, &"Check all reports. ".repeat(3000));
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Incomplete, false)
    );
    assert!(out.evidence.contains("context budget"), "{}", out.evidence);
    assert_eq!(r.agent.stats.requests, 1);
    assert_eq!(r.agent.stats.goal_checks, 0);
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
}

#[tokio::test]
async fn goal_material_is_redacted_before_and_after_shortening() {
    // This fabricated marker would straddle the summary's cutoff.
    let marker = "demo-marker-private";
    let summary = format!("{}{}", "a".repeat(3990), marker);
    let mut r = rig(
        "agent-goal-redaction",
        AgentConfig::new("mock"),
        vec![
            fixed(MockTurn::calls(
                "",
                vec![("finish", json!({"summary":summary,"unverified":marker}))],
            )),
            fixed(MockTurn::say("NOT MET")),
        ],
    );
    r.agent.sess.secrets = vec![marker.into()].into();
    r.agent.cfg.max_turns = 1;
    with_goal(&mut r, &format!("Check {marker}."));
    r.agent.run(TASK.into(), &CancellationToken::new()).await;
    let material = &requests(&r)[1][1].content;
    assert!(!material.contains("demo-mark"));
    assert_eq!(material.matches("[redacted]").count(), 3);
}

#[tokio::test]
async fn a_terminal_contract_failure_does_not_spend_a_goal_request() {
    let mut cfg = AgentConfig::new("mock");
    cfg.features.protect = true;
    cfg.max_turns = 1;
    let mut r = rig(
        "agent-contract-goal",
        cfg,
        vec![upper("beta", "BETA"), fixed(MockTurn::say("MET"))],
    );
    with_goal(&mut r, "Read the existing file only.");
    let out = r
        .agent
        .run(
            "Audit `n.txt`. Do not edit `n.txt`.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.verified),
        (FinishStatus::Incomplete, false)
    );
    assert!(out.evidence.contains("contract unmet"), "{}", out.evidence);
    assert_eq!(r.agent.stats.requests, 1);
    assert_eq!(r.agent.stats.goal_checks, 0);
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
}

#[tokio::test]
async fn stopping_during_the_check_stops_the_run() {
    let cancel = CancellationToken::new();
    let stop = {
        let cancel = cancel.clone();
        Box::new(move |_: &[Message]| {
            cancel.cancel();
            MockTurn::say("MET")
        }) as TurnFn
    };
    let mut r = rig(
        "agent-goal-stop",
        AgentConfig::new("mock"),
        vec![upper("beta", "BETA"), stop],
    );
    with_goal(&mut r, "beta is upper case");
    let out = r.agent.run(TASK.into(), &cancel).await;
    assert_eq!(
        (out.status, out.summary.as_str()),
        (FinishStatus::Stopped, "Stopped by the user.")
    );
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
    assert!(
        !goal_events(&r)
            .iter()
            .any(|(state, ..)| *state == GoalState::Met)
    );
}

#[tokio::test]
async fn on_the_last_reply_the_check_is_made_and_recorded_but_nothing_can_follow_it() {
    let edit = || {
        fixed(MockTurn::calls(
            "",
            vec![(
                "edit",
                json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
            )],
        ))
    };
    let last = || {
        fixed(MockTurn::calls(
            "",
            vec![
                (
                    "shell",
                    json!({"cmd": "grep -qx BETA n.txt", "expect_exit": "0"}),
                ),
                ("finish", json!({"summary": "beta is done, gamma is not"})),
            ],
        ))
    };
    let two_replies = || AgentConfig {
        max_turns: 2,
        ..AgentConfig::new("mock")
    };

    let mut r = rig(
        "agent-goal-landing",
        two_replies(),
        vec![
            edit(),
            last(),
            fixed(MockTurn::say("NOT MET\nGamma was not done.")),
        ],
    );
    with_goal(&mut r, "lines two and three are upper case");
    let out = r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, r.agent.stats.turns, requests(&r).len()),
        (FinishStatus::Incomplete, 2, 3)
    );
    assert!(
        out.evidence
            .ends_with("; goal not met: Gamma was not done."),
        "{}",
        out.evidence
    );
    assert_eq!(r.agent.goal().map(|g| g.met), Some(false));
    assert!(matches!(
        goal_events(&r).last(),
        Some((GoalState::NotMet, ..))
    ));

    let mut r = rig(
        "agent-goal-landed",
        two_replies(),
        vec![
            edit(),
            last(),
            fixed(MockTurn::say("MET\nThe goal as stated holds.")),
        ],
    );
    with_goal(&mut r, "line two is upper case");
    r.agent.run(TASK.into(), &CancellationToken::new()).await;
    assert_eq!(r.agent.goal().map(|g| g.met), Some(true));
}

#[tokio::test]
async fn an_answer_in_prose_is_checked_against_the_goal_too() {
    let mut cfg = AgentConfig::new("mock");
    cfg.interactive = true;
    let turns = vec![
        fixed(MockTurn::say("I think that is it.")),
        fixed(MockTurn::say("NOT MET\nNothing was run.")),
        fixed(MockTurn::say("Ran it: all lines are right.")),
        fixed(MockTurn::say("MET")),
    ];
    let mut r = rig("agent-goal-prose", cfg, turns);
    with_goal(&mut r, "n.txt has three lines");
    let out = r
        .agent
        .run(
            "Count the lines of n.txt.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(
        (out.status, out.summary.as_str(), r.agent.stats.turns),
        (FinishStatus::Yielded, "Ran it: all lines are right.", 2)
    );
    assert!(r.agent.goal().is_some_and(|g| g.met));
    assert!(
        requests(&r)[2]
            .last()
            .unwrap()
            .content
            .starts_with("[harness] The session goal is not met yet: Nothing was run.")
    );
    assert!(
        requests(&r)[1][1]
            .content
            .contains("<worker_summary>\nI think that is it.\n</worker_summary>")
    );
}

#[tokio::test]
async fn goal_commands_are_answered_by_the_session_and_cost_no_request() {
    let mut r = rig("agent-goal-command", AgentConfig::new("mock"), vec![]);
    r.agent.goal_command("/goal", goal::Command::Show).await;
    r.agent
        .goal_command("/goal tests pass", goal::Command::Set("tests pass".into()))
        .await;
    r.agent.goal_command("/goal", goal::Command::Show).await;
    r.agent
        .goal_command("/goal clear", goal::Command::Clear)
        .await;
    r.agent
        .goal_command("/goal clear", goal::Command::Clear)
        .await;
    assert!(requests(&r).is_empty() && r.agent.goal().is_none());
    let log: Vec<String> = events(&r)
        .iter()
        .map(|e| match e {
            EventKind::User { text, .. } => format!("user {text}"),
            EventKind::Goal {
                state,
                text,
                detail,
            } => format!("{state:?} {text:?} {detail:?}"),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        log,
        [
            "user /goal",
            "Shown \"\" \"\"",
            "user /goal tests pass",
            "Set \"tests pass\" \"\"",
            "user /goal",
            "Shown \"tests pass\" \"not met yet\"",
            "user /goal clear",
            "Cleared \"tests pass\" \"\"",
            "user /goal clear",
            "Cleared \"\" \"\"",
        ]
    );
}

fn git(r: &Rig, script: &str) {
    assert!(
        std::process::Command::new("bash")
            .arg("-c")
            .arg(script)
            .current_dir(&r.agent.sess.ws.root)
            .output()
            .unwrap()
            .status
            .success(),
        "{script}"
    );
}

const COMMIT: &str =
    "git -c user.name=t -c user.email=t@localhost -c commit.gpgsign=false commit -q -m base";

#[tokio::test]
async fn in_a_repository_the_check_is_shown_the_diff_of_the_session_and_not_the_work_that_was_there_before()
 {
    let edit = fixed(MockTurn::calls(
        "",
        vec![
            (
                "edit",
                json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
            ),
            ("write", json!({"path": "scratch.txt", "content": "tmp\n"})),
            (
                "shell",
                json!({"cmd": "grep -qx BETA n.txt", "expect_exit": "0"}),
            ),
            ("finish", json!({"summary": "done"})),
        ],
    ));
    let mut r = rig(
        "agent-goal-git",
        AgentConfig::new("mock"),
        vec![edit, fixed(MockTurn::say("MET"))],
    );
    git(
        &r,
        &format!("printf 'mine\\n' > wip.txt && git init -q && git add n.txt && {COMMIT}"),
    );
    with_goal(&mut r, "n.txt says BETA");
    r.agent.run(TASK.into(), &CancellationToken::new()).await;
    let shown = requests(&r)[1][1].content.clone();
    // Its own two files and the diff of the tracked one; not the file that lay there before.
    assert!(shown.contains("<changes>\nPaths (`git status --short`):\n M n.txt\n?? scratch.txt\nDiff of the tracked files (`git diff HEAD`):\n"), "{shown}");
    assert!(
        shown.contains("\n-beta\n+BETA\n") && !shown.contains("wip.txt"),
        "{shown}"
    );
}

/// Whether the session had a baseline of the uncommitted work once it had run.
async fn baseline_taken(name: &str, features: Features, goal: Option<&str>) -> bool {
    let mut r = rig(
        name,
        AgentConfig {
            features,
            interactive: true,
            ..AgentConfig::new("mock")
        },
        vec![fixed(MockTurn::say("fine")), fixed(MockTurn::say("MET"))],
    );
    git(&r, &format!("git init -q && git add n.txt && {COMMIT}"));
    if let Some(goal) = goal {
        with_goal(&mut r, goal);
    }
    r.agent
        .run("Look at n.txt.".into(), &CancellationToken::new())
        .await;
    r.agent.sess.baseline.is_some()
}

#[tokio::test]
async fn the_baseline_of_the_uncommitted_work_is_taken_where_the_mode_tracks_changes_or_there_is_a_goal()
 {
    assert!(
        baseline_taken("agent-baseline", Features::sage(), None).await,
        "taken whenever the mode tracks changes"
    );
    assert!(
        !baseline_taken("agent-baseline-classic", Features::classic(), None).await,
        "the plain loop tracks nothing"
    );
    assert!(
        baseline_taken(
            "agent-baseline-goal",
            Features::classic(),
            Some("n.txt is read")
        )
        .await,
        "unless there is a goal to check"
    );
}

#[tokio::test]
async fn a_goal_is_checked_in_the_classic_loop_too() {
    let cfg = AgentConfig {
        features: Features::classic(),
        ..AgentConfig::new("mock")
    };
    let edit = fixed(MockTurn::calls(
        "",
        vec![
            (
                "edit",
                json!({"path": "n.txt", "old": "beta", "new": "BETA"}),
            ),
            ("finish", json!({"summary": "done"})),
        ],
    ));
    let mut r = rig(
        "agent-goal-classic",
        cfg,
        vec![
            edit,
            fixed(MockTurn::say("NOT MET\nNothing was run.")),
            finish(),
            fixed(MockTurn::say("MET")),
        ],
    );
    with_goal(&mut r, "n.txt says BETA");
    let out = r.agent.run("fix".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, r.agent.stats.goal_checks, requests(&r).len()),
        (FinishStatus::Done, 2, 4)
    );
    assert!(
        requests(&r)[1][1]
            .content
            .contains("not tracked in classic mode")
            && out.evidence.ends_with("; goal met"),
        "{}",
        out.evidence
    );
}

#[tokio::test]
async fn an_effort_the_user_fixed_is_kept_in_every_mode() {
    let read = || {
        fixed(MockTurn::calls(
            "",
            vec![("read", json!({"path": "n.txt"}))],
        ))
    };
    for (name, features) in [("sage", Features::sage()), ("default", Features::classic())] {
        let mut cfg = AgentConfig::new("mock");
        cfg.features = features;
        cfg.effort = EffortPolicy::Fixed(Effort::Max);
        let turns = vec![
            fixed(MockTurn::fail(ProviderError::Overthinking(100_000))),
            read(),
            finish(),
        ];
        let mut r = rig(&format!("agent-max-{name}"), cfg, turns);
        let out = r
            .agent
            .run("How long is n.txt?".into(), &CancellationToken::new())
            .await;
        assert_eq!(out.status, FinishStatus::Done, "{name}");
        // At `max` a reply may think as long as a reply is ever allowed to, whatever the mode. One
        // that did nothing else is asked for again a level lower, and then the session is back.
        let asked: Vec<(Effort, usize)> = shapes(&r)
            .iter()
            .map(|s| (s.effort, s.reasoning_cap))
            .collect();
        assert_eq!(
            asked,
            [
                (Effort::Max, LONG_THOUGHT_CHARS),
                (Effort::High, 0),
                (Effort::Max, LONG_THOUGHT_CHARS)
            ],
            "{name}"
        );
        let moves: Vec<(String, String)> = events(&r)
            .into_iter()
            .filter_map(|e| {
                if let EventKind::Effort { from, to, .. } = e {
                    Some((from, to))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            moves,
            [
                ("max".to_string(), "high".to_string()),
                ("high".to_string(), "max".to_string())
            ],
            "{name}"
        );
        assert_eq!(r.agent.effort(), Effort::Max, "{name}");
    }

    // An effort left to the harness stays where such a reply took it, and thinks under the usual cap.
    let mut cfg = AgentConfig::new("mock");
    cfg.effort = EffortPolicy::Ratchet(Effort::High);
    let mut r = rig(
        "agent-ratchet-cut",
        cfg,
        vec![
            fixed(MockTurn::fail(ProviderError::Overthinking(100_000))),
            read(),
            finish(),
        ],
    );
    r.agent
        .run("How long is n.txt?".into(), &CancellationToken::new())
        .await;
    assert_eq!(
        shapes(&r)
            .iter()
            .map(|s| (s.effort, s.reasoning_cap))
            .collect::<Vec<_>>(),
        [(Effort::High, 0), (Effort::Low, 0), (Effort::Low, 0)]
    );
}
#[tokio::test]
async fn guard_files_holds_finish_until_a_protected_file_is_restored_and_is_off_by_default() {
    let task = "Audit `n.txt` and report. Do not edit `n.txt`.";
    let touch_forbidden = || upper("beta", "BETA");
    let restore = fixed(MockTurn::calls(
        "",
        vec![
            (
                "edit",
                json!({"path": "n.txt", "old": "BETA", "new": "beta"}),
            ),
            (
                "shell",
                json!({"cmd": "grep -qx beta n.txt", "expect_exit": "0"}),
            ),
            ("finish", json!({"summary": "restored"})),
        ],
    ));
    // With `protect`, touching a protected file holds `finish` until the file is restored.
    let mut cfg = AgentConfig::new("mock");
    cfg.features.protect = true;
    let mut r = rig(
        "agent-contract-protected",
        cfg,
        vec![touch_forbidden(), restore],
    );
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.verified, r.agent.stats.turns),
        (FinishStatus::Done, true, 2)
    );
    assert!(
        requests(&r)[1]
            .last()
            .unwrap()
            .content
            .contains("`n.txt` was modified, though the task says not to change it")
    );
    assert_eq!(
        std::fs::read_to_string(r.agent.sess.ws.root.join("n.txt")).unwrap(),
        "alpha\nbeta\ngamma\n"
    );

    // As Sage comes, the model is trusted with the task's words.
    let mut r = rig(
        "agent-contract-off",
        AgentConfig::new("mock"),
        vec![touch_forbidden()],
    );
    let out = r.agent.run(task.into(), &CancellationToken::new()).await;
    assert_eq!((out.status, r.agent.stats.turns), (FinishStatus::Done, 1));
}

#[tokio::test]
async fn deep_review_stop_does_not_wait_for_pending_workspace_scan() {
    let mut r = rig("agent-stopped-scan", AgentConfig::new("mock"), vec![]);
    r.agent.first_message = false;
    r.agent.pending_baseline = Some(tokio::spawn(std::future::pending()));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        r.agent.run("Stop now".into(), &cancel),
    )
    .await
    .expect("a pending scan must not hold up Stop");
    assert_eq!(result.status, FinishStatus::Stopped);
}

#[tokio::test]
async fn deep_review_long_but_valid_time_budget_does_not_panic() {
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("bootstrap").unwrap();
    cfg.set_run_limits(None, Some(u64::MAX));
    cfg.interactive = true;
    let mut r = rig(
        "agent-largest-time-budget",
        cfg,
        vec![fixed(MockTurn::say("Done"))],
    );
    let result = r
        .agent
        .run("Say done".into(), &CancellationToken::new())
        .await;
    assert_eq!(result.summary, "Done");
}

#[tokio::test]
async fn a_reply_still_coming_when_the_time_budget_runs_out_is_cut_and_booked() {
    let slow = MockTurn::calls(
        &"thinking it over ".repeat(400),
        vec![("read", json!({"path": "n.txt"}))],
    );
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("bootstrap").unwrap();
    cfg.time_budget = Some(Duration::from_secs(1));
    let mut r = rig("agent-deadline", cfg, vec![]);
    let mut provider = MockProvider::new(vec![fixed(slow)]);
    // About ten seconds of streaming.
    provider.chunk_delay_ms = 20;
    r.agent.provider = Arc::new(Provider::Mock(provider));
    let started = Instant::now();
    let out = r
        .agent
        .run("Read n.txt.".into(), &CancellationToken::new())
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out.status, FinishStatus::Budget);
    assert!(out.summary.contains("time budget"), "{}", out.summary);
    // What the cut reply streamed, and its prompt, are in the figures.
    assert!(r.agent.stats.output_tokens > 0 && r.agent.stats.prompt_tokens > 0);
    assert_eq!(
        r.agent.sess.deadline, None,
        "the next message starts afresh"
    );
}

#[tokio::test]
async fn after_the_last_cut_for_reasoning_without_acting_the_next_reply_is_the_last() {
    let cut = || fixed(MockTurn::fail(ProviderError::Overthinking(70_000)));
    let read = || {
        fixed(MockTurn::calls(
            "",
            vec![("read", json!({"path": "n.txt"}))],
        ))
    };
    // It acts but does not finish: the run ends there, as out of its budget.
    let mut r = rig(
        "agent-wrap-up",
        AgentConfig::new("mock"),
        vec![cut(), cut(), cut(), read(), read()],
    );
    let out = r
        .agent
        .run("How long is n.txt?".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Budget);
    assert!(
        out.summary.contains("cut off three times"),
        "{}",
        out.summary
    );
    let sent = requests(&r);
    assert_eq!(sent.len(), 4);
    assert!(
        sent[3].last().unwrap().content.contains(WRAP_UP_NOTE),
        "{:?}",
        sent[3].last()
    );
    // It finishes: taken as it stands, as on the last reply of any budget.
    let mut r = rig(
        "agent-wrap-up-finish",
        AgentConfig::new("mock"),
        vec![cut(), cut(), cut(), finish()],
    );
    let out = r
        .agent
        .run("How long is n.txt?".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Done);
    // Cut a fourth time, it fails as before.
    let mut r = rig(
        "agent-wrap-up-fails",
        AgentConfig::new("mock"),
        vec![cut(), cut(), cut(), cut()],
    );
    let out = r
        .agent
        .run("How long is n.txt?".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Error);
}

#[tokio::test]
async fn what_a_cut_or_failed_reply_streamed_is_booked() {
    let looped = MockTurn {
        reasoning: "a".repeat(4000),
        ..MockTurn::fail(ProviderError::Degenerate)
    };
    let mut r = rig(
        "agent-booked",
        AgentConfig::new("mock"),
        vec![fixed(looped), finish()],
    );
    r.agent
        .run("How long is n.txt?".into(), &CancellationToken::new())
        .await;
    let (mut prompt, mut output) = (0, 0);
    for e in events(&r) {
        if let EventKind::Model { usage, .. } = e {
            prompt += usage.prompt;
            output += usage.output;
        }
    }
    // Beside the reply that finished: the one that looped, its 1,000 tokens and its prompt.
    assert_eq!(r.agent.stats.output_tokens, output + 1000);
    assert_eq!(r.agent.stats.reasoning_tokens, 1000);
    assert!(r.agent.stats.prompt_tokens > prompt);

    // An attempt that streamed and then failed is booked; one that failed before a word is not.
    let mut r = rig("agent-booked-retries", AgentConfig::new("mock"), vec![]);
    let streamed = Streamed::default();
    streamed.seen(true, 400);
    streamed.retried();
    streamed.retried();
    streamed.seen(false, 80);
    r.agent.book_unreported(&streamed, false, (1000, 900));
    let s = &r.agent.stats;
    assert_eq!(
        (
            s.prompt_tokens,
            s.cached_tokens,
            s.output_tokens,
            s.reasoning_tokens
        ),
        (1000, 900, 100, 100)
    );
}

#[tokio::test]
async fn the_request_cap_after_retries_limits_whether_rebuying_the_prefix_can_pay() {
    // At these prices and sizes two more readings cannot pay for rewriting the
    // suffix, but three can. Ten replies consumed twelve requests in this run.
    for (cap, pays) in [(14, false), (15, true)] {
        let cfg = AgentConfig {
            max_requests: Some(cap),
            ..AgentConfig::new("mock")
        };
        let mut r = rig(&format!("decay-cap-{cap}"), cfg, vec![]);
        r.agent.sess.prices = prices_for("glm-5.3");
        r.agent.requests_before = 5;
        r.agent.stats.requests = 17;
        r.agent
            .ctx
            .push_tool("old", "x".repeat(40_000), "[old]".into());
        for i in 0..KEEP_RECENT_MESSAGES {
            r.agent
                .ctx
                .push_tool(&format!("new{i}"), "y".repeat(2_000), "[new]".into());
        }
        let (drop, suffix) = r.agent.ctx.decay_estimate(KEEP_RECENT_MESSAGES, true);
        let prices = r.agent.sess.prices.unwrap();
        assert_eq!(
            prices.decay_pays_off(drop / 4, suffix / 4, f64::from(cap - 12)),
            pays
        );
        let before = r.agent.provider.wire_messages(&r.agent.ctx.messages);
        r.agent.maybe_decay(10, false, Instant::now());
        let after = r.agent.provider.wire_messages(&r.agent.ctx.messages);
        assert_eq!(before != after, pays, "request limit {cap}");
        assert_eq!(
            events(&r)
                .iter()
                .any(|e| matches!(e, EventKind::Decay { .. })),
            pays
        );
    }
}

#[tokio::test]
async fn old_observations_are_trimmed_only_where_enough_replies_are_left_to_pay_for_it() {
    let glm = |r: &mut Rig| {
        r.agent.sess.prices = prices_for("glm-5.3");
        // Old, bulky results, then a dozen recent messages that are kept as they are.
        for i in 0..4 {
            r.agent
                .ctx
                .push_tool(&format!("old{i}"), "x".repeat(40_000), "[old]".into());
        }
        for i in 0..KEEP_RECENT_MESSAGES {
            r.agent
                .ctx
                .push_tool(&format!("new{i}"), "y".repeat(5_000), "[new]".into());
        }
    };
    let decays = |r: &Rig| {
        events(r)
            .iter()
            .filter(|e| matches!(e, EventKind::Decay { .. }))
            .count()
    };
    let started = Instant::now();
    // Many replies left: it pays.
    let mut r = rig("agent-decay-pays", AgentConfig::new("mock"), vec![]);
    glm(&mut r);
    r.agent.maybe_decay(10, false, started);
    assert_eq!(decays(&r), 1);
    // The last reply of the budget, or one more after this: it would not.
    for (name, landing, max_turns) in [("last", true, 80), ("one-left", false, 11)] {
        let mut cfg = AgentConfig::new("mock");
        cfg.max_turns = max_turns;
        let mut r = rig(&format!("agent-decay-{name}"), cfg, vec![]);
        glm(&mut r);
        r.agent.maybe_decay(10, landing, started);
        assert_eq!(decays(&r), 0, "{name}");
    }
}

#[tokio::test]
async fn a_file_the_task_asks_for_is_left_to_the_model() {
    let mut r = rig(
        "agent-missing-final-deliverable",
        AgentConfig::new("mock"),
        vec![finish()],
    );
    let out = r
        .agent
        .run(
            "Create `findings.json` with your findings.".into(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!((out.status, r.agent.stats.turns), (FinishStatus::Done, 1));
}

#[tokio::test]
async fn broad_search_does_not_exhaust_the_context_before_the_next_request() {
    for (name, glyph, patterns) in [
        ("agent-unicode-search", "🍏", vec!["needle"]),
        ("agent-batched-search", "x", vec!["needle", "eedl", "edle"]),
    ] {
        let queries = patterns
            .iter()
            .map(|p| ("search", json!({"pattern":p,"context":6})))
            .collect();
        let mut r = rig(
            name,
            AgentConfig::new("mock"),
            vec![fixed(MockTurn::calls("", queries)), finish()],
        );
        let body = (0..13)
            .map(|j| {
                format!(
                    "{} {}\n",
                    if j == 6 { "needle" } else { "nearby" },
                    glyph.repeat(230)
                )
            })
            .collect::<String>();
        for i in 0..60 {
            std::fs::write(r.agent.sess.ws.root.join(format!("snippet{i}.txt")), &body).unwrap();
        }
        let out = r
            .agent
            .run("Review the project.".into(), &CancellationToken::new())
            .await;
        assert_eq!(out.status, FinishStatus::Done, "{name}: {}", out.summary);
        let sent = requests(&r);
        assert_eq!(sent.len(), 2);
        let tools: Vec<_> = sent[1].iter().filter(|m| m.role == Role::Tool).collect();
        assert_eq!(tools.len(), patterns.len());
        for tool in tools {
            assert_eq!(tool.content.matches("|needle ").count(), 60);
            assert!(tool.content.contains("narrow"));
        }
    }
}

#[tokio::test]
async fn the_first_message_states_the_actual_wall_time_and_request_cap() {
    for (i, secs, time) in [
        (0, 1, "1 second"),
        (1, 12, "12 seconds"),
        (2, 60, "1 minute"),
        (3, 119, "119 seconds"),
        (4, 180, "3 minutes"),
    ] {
        let mut cfg = AgentConfig::new("mock");
        cfg.time_budget = Some(Duration::from_secs(secs));
        cfg.max_requests = Some(1);
        let mut r = rig(&format!("agent-budget-{i}"), cfg, vec![finish()]);
        r.agent
            .run("Check.".into(), &CancellationToken::new())
            .await;
        let sent = requests(&r);
        let expected = format!("Budget: 1 reply and {time}.");
        assert!(
            sent[0][1].content.contains(&expected),
            "{}",
            sent[0][1].content
        );
    }
}

#[tokio::test]
async fn oversized_history_drops_sealed_exchanges_and_retains_the_task() {
    let think = "reasoning ".repeat(2_000);
    let mut turns: Vec<TurnFn> = (0..4)
        .map(|_| {
            fixed(MockTurn::calls(
                &think,
                vec![("read", json!({"path":"n.txt"}))],
            ))
        })
        .collect();
    turns.push(finish());
    let mut r = rig(
        "agent-bounded-history",
        AgentConfig {
            context_limit: 12_000,
            ..AgentConfig::new("mock")
        },
        turns,
    );
    let outcome = r
        .agent
        .run("Read n.txt.".into(), &CancellationToken::new())
        .await;
    assert_eq!(outcome.status, FinishStatus::Done);
    let sent = requests(&r);
    assert_eq!(sent.len(), 5);
    let last = sent.last().unwrap();
    assert!(last[1].content.contains("Read n.txt."));
    assert!(last.iter().filter(|m| m.reasoning.is_some()).count() < 4);
    for (i, message) in last
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.tool_calls.is_empty())
    {
        assert_eq!(
            last[i + 1].tool_call_id.as_deref(),
            Some(message.tool_calls[0].id.as_str())
        );
    }
}

#[tokio::test]
async fn a_finish_accepted_in_the_reply_that_used_up_the_time_is_the_outcome() {
    // The last reply the budget allows: a command that runs into the deadline, then the report.
    let reply = MockTurn::calls(
        "",
        vec![
            ("shell", json!({"cmd": "sleep 5", "expect_exit": "0"})),
            ("finish", json!({"summary": "half of it is done"})),
        ],
    );
    let mut cfg = AgentConfig::new("mock");
    cfg.features = Features::sage().without("bootstrap").unwrap();
    cfg.time_budget = Some(Duration::from_secs(1));
    cfg.max_turns = 1;
    let mut r = rig("agent-deadline-finish", cfg, vec![fixed(reply)]);
    let out = r
        .agent
        .run("Do it.".into(), &CancellationToken::new())
        .await;
    assert_eq!(out.status, FinishStatus::Done, "{}", out.summary);
    assert_eq!(out.summary, "half of it is done");
    assert!(!out.verified);
}

/// A local OpenAI-style endpoint that streams `bodies` in turn, one per request, and counts them.
async fn streaming_endpoint(bodies: Vec<String>) -> (String, Arc<std::sync::atomic::AtomicU32>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let count = served.clone();
    tokio::spawn(async move {
        let mut bodies = bodies.into_iter();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                if let Some(head) = text.find("\r\n\r\n") {
                    let length = text[..head]
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= head + 4 + length {
                        break;
                    }
                }
                match socket.read(&mut chunk).await {
                    Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            count.fetch_add(1, Ordering::SeqCst);
            let body = bodies.next().unwrap_or_default();
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{address}/v1"), served)
}

#[tokio::test]
async fn chopped_tool_arguments_do_not_poison_followup_requests() {
    use crate::provider::openai::{Dialect, OpenAiProvider};
    let chopped = r#"{"question":"What should I do with “aaa” —"#;
    let valid = r#"{"path":"n.txt"}"#;
    for keep_prefix in [false, true] {
        let mut calls = Vec::new();
        if keep_prefix {
            calls.push(json!({"index":0,"id":"read","function":{"name":"read","arguments":valid}}));
        }
        calls.push(
            json!({"index":calls.len(),"id":"bad","function":{"name":"ask","arguments":chopped}}),
        );
        let reply = json!({
            "choices":[{"delta":{"tool_calls":calls},"finish_reason":"length"}],
            "usage":{"prompt_tokens":2965,"completion_tokens":83}
        });
        let ask = json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"good","function":{"name":"ask","arguments":r#"{"question":"What would you like to do?"}"#}}
        ]},"finish_reason":"tool_calls"}]});
        let sse = |v| format!("data: {v}\n\ndata: [DONE]\n\n");
        let (url, served) = streaming_endpoint(vec![sse(reply), sse(ask)]).await;
        let provider = OpenAiProvider::new(&url, "", "m", Dialect::OpenAi).unwrap();
        let mut cfg = AgentConfig::new("m");
        cfg.interactive = true;
        let mut r = rig("agent-chopped-tool-arguments", cfg, vec![]);
        r.agent.provider = Arc::new(Provider::OpenAi(provider));
        let cancel = CancellationToken::new();

        let out = r.agent.run("aaa".into(), &cancel).await;
        assert_eq!(out.status, FinishStatus::Incomplete);
        assert!(out.summary.contains("larger context window or reply limit"));
        assert_eq!(served.load(Ordering::SeqCst), 1);
        assert_eq!((r.agent.stats.requests, r.agent.stats.retries), (1, 0));
        assert_eq!(r.agent.stats.output_tokens, 83);
        assert_eq!(r.agent.stats.steps, u32::from(keep_prefix));
        assert!(events(&r).iter().any(|e| matches!(
            e, EventKind::Model { calls, finish, .. }
                if finish == "length" && calls.last().is_some_and(|c| c.arguments == chopped)
        )));
        assert!(
            !events(&r)
                .iter()
                .any(|e| matches!(e, EventKind::Question { .. } | EventKind::Retry { .. }))
        );
        let history = r.agent.provider.wire_messages(&r.agent.ctx.messages);
        let history: Vec<serde_json::Value> = serde_json::from_str(&history).unwrap();
        let calls: Vec<_> = history
            .iter()
            .filter_map(|m| m["tool_calls"].as_array())
            .flatten()
            .collect();
        let results: Vec<_> = history.iter().filter(|m| m["role"] == "tool").collect();
        let expected = usize::from(keep_prefix);
        assert_eq!((calls.len(), results.len()), (expected, expected));
        if keep_prefix {
            assert_eq!(calls[0]["function"]["arguments"], valid);
            assert_eq!(calls[0]["id"], results[0]["tool_call_id"]);
            assert!(results[0]["content"].as_str().unwrap().contains("alpha"));
        }

        let out = r.agent.run("Try again".into(), &cancel).await;
        assert_eq!(
            (out.status, out.summary.as_str()),
            (FinishStatus::Yielded, "What would you like to do?")
        );
        assert_eq!(served.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn streamed_tool_arguments_and_real_retries_count_even_on_terminal_failure() {
    use crate::provider::openai::{Dialect, OpenAiProvider};
    let fragment = json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"function":{"name":"finish","arguments":"x".repeat(4096)}
    }]}}]});
    let cut = format!("data: {fragment}\n\n");
    let refused = r#"data: {"error":{"code":400,"message":"invalid"}}

"#;
    let complete = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"f1","function":{"name":"finish","arguments":"{\"summary\":\"done\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":200,"completion_tokens":20}}

data: [DONE]

"#;
    for (name, last, status, extra) in [
        ("agent-cost-retry-ok", complete, FinishStatus::Done, 20),
        ("agent-cost-retry-error", refused, FinishStatus::Error, 0),
    ] {
        let (url, served) = streaming_endpoint(vec![cut.clone(), last.to_string()]).await;
        let mut provider = OpenAiProvider::new(&url, "", "m", Dialect::OpenAi).unwrap();
        provider.max_retries = 1;
        let mut r = rig(name, AgentConfig::new("m"), vec![]);
        r.agent.provider = Arc::new(Provider::OpenAi(provider));
        let out = r
            .agent
            .run("Finish.".into(), &CancellationToken::new())
            .await;
        assert_eq!(out.status, status);
        let s = &r.agent.stats;
        assert_eq!(served.load(Ordering::SeqCst), 2);
        assert_eq!((s.requests, s.retries), (2, 1));
        assert_eq!(s.output_tokens, 1024 + extra);
        assert!(s.prompt_tokens > 200);
        assert_eq!(s.reasoning_tokens, 0);
        assert!(s.estimated_usage);
        assert!(
            !events(&r)
                .iter()
                .any(|e| matches!(e, EventKind::Delta { text, .. } if text.contains("xxxxxxxx")))
        );
    }
}

#[tokio::test]
async fn unpriced_requests_in_a_mixed_session_are_not_a_total_price() {
    let mut r = rig(
        "agent-cost-mixed",
        AgentConfig::new("gpt-6-luna"),
        vec![finish()],
    );
    r.agent.sess.prices = prices_for("gpt-6-luna");
    let cancel = CancellationToken::new();
    r.agent.run("First".into(), &cancel).await;
    let first = r.agent.stats.cost;
    assert!(r.agent.stats.priced && first > 0.0);
    r.agent.retune(Retune {
        provider: Some((
            Provider::Mock(MockProvider::new(vec![finish()])),
            "other".into(),
            "fixture".into(),
        )),
        ..Retune::default()
    });
    r.agent.run("Second".into(), &cancel).await;
    let s = &r.agent.stats;
    assert_eq!(s.cost, first);
    assert_eq!(s.requests, 2);
    assert!(s.unpriced_usage && s.priced);
    assert!(!s.estimated_usage);
}

#[tokio::test]
async fn an_empty_reply_is_booked_once_and_answered_with_a_note_not_retried() {
    use crate::provider::openai::{Dialect, OpenAiProvider};
    let empty = [
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":20000,"completion_tokens":1}}"#,
    ];
    let finish = [
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"f1","type":"function","function":{"name":"finish","arguments":"{\"summary\":\"hi\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":20100,"completion_tokens":9}}"#,
    ];
    let sse = |chunks: &[&str]| {
        let mut body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
        body.push_str("data: [DONE]\n\n");
        body
    };
    let (url, served) = streaming_endpoint(vec![sse(&empty), sse(&finish)]).await;
    let mut provider = OpenAiProvider::new(&url, "k", "m", Dialect::DeepSeek).unwrap();
    provider.max_retries = 2;
    let sess = test_session("agent-empty-reply", Features::sage());
    let sink = Arc::new(MemorySink::default());
    let mut agent = Agent::new(
        Provider::OpenAi(provider),
        sess,
        AgentConfig::new("m"),
        sink.clone(),
        Arc::new(Approvals::default()),
    );
    let out = agent.run("Say hi.".into(), &CancellationToken::new()).await;
    assert_eq!(
        (out.status, out.summary.as_str()),
        (FinishStatus::Done, "hi")
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        2,
        "no retry of the empty reply"
    );
    assert_eq!(
        (
            agent.stats.requests,
            agent.stats.retries,
            agent.stats.prompt_tokens
        ),
        (2, 0, 40_100),
        "both replies are booked"
    );
    assert!(sink.events.lock().unwrap().iter().any(|e| matches!(
        e,
        EventKind::Note { kind, .. } if kind == "empty"
    )));
}

#[tokio::test]
async fn provider_refusal_is_terminal_without_reasking_in_unattended_mode() {
    let mut turn = MockTurn::say("This request was declined.");
    turn.finish = Some("refusal".to_string());
    let mut r = rig(
        "agent-declined-once",
        AgentConfig::new("mock"),
        vec![fixed(turn)],
    );
    let out = r.agent.run("Task.".into(), &CancellationToken::new()).await;
    assert_eq!(out.status, FinishStatus::Incomplete);
    assert_eq!(out.summary, "This request was declined.");
    assert_eq!(requests(&r).len(), 1);
}

#[test]
fn thinking_is_timed_from_the_request_to_its_last_word() {
    let ms = |s: &Streamed| s.thought_ms.load(Ordering::Relaxed);
    let wait = || std::thread::sleep(Duration::from_millis(30));
    let s = Streamed::default();
    s.started();
    s.seen(false, 5);
    assert_eq!(ms(&s), 0, "an answer is not a thought");
    wait();
    s.seen(true, 5);
    let first = ms(&s);
    assert!(first >= 30);
    // The answer that follows does not count, nor does an attempt that failed.
    wait();
    s.seen(false, 5);
    assert_eq!(ms(&s), first);
    s.started();
    assert_eq!(ms(&s), 0);
}
