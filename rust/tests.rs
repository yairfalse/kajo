use crate::{
    agent_context, inspect,
    transport::{self, Server},
    worktree_changes, AgentTool, Request, Selection, Workspace, VERSION,
};
use std::{
    fs::{self, DirBuilder},
    io::Write,
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

#[path = "../Tests/program/mod.rs"]
pub(crate) mod program;

#[test]
fn workspace_directory_keeps_named_layout_when_recency_changes() {
    use crate::navigation::{self, Tab};

    let fixture = Fixture::new();
    let tab = Tab {
        title: Some("Build".into()),
        directory: "/project/subdir".into(),
        split_directory: Some("/elsewhere".into()),
        stacked: true,
    };
    navigation::remember(&fixture.0, "/project").unwrap();
    navigation::save(&fixture.0, "/project", "  Project A  ", vec![tab.clone()]).unwrap();
    navigation::remember(&fixture.0, "/other").unwrap();

    let reloaded = navigation::load(&fixture.0).unwrap();
    assert_eq!(reloaded[0].root, "/other");
    assert_eq!(reloaded[1].name.as_deref(), Some("Project A"));
    assert_eq!(reloaded[1].tabs, [tab]);

    navigation::remember(&fixture.0, "/project").unwrap();
    let reloaded = navigation::load(&fixture.0).unwrap();
    assert_eq!(reloaded[0].root, "/project");
    assert_eq!(reloaded[0].name.as_deref(), Some("Project A"));
    assert_eq!(reloaded.len(), 2);
    assert!(navigation::remember(&fixture.0, "relative").is_err());

    crate::context::record_attention(&fixture.0, "/project", "Review", None).unwrap();
    navigation::forget(&fixture.0, "/project").unwrap();
    assert_eq!(navigation::load(&fixture.0).unwrap().len(), 1);
    assert_eq!(
        crate::context::snapshot(&fixture.0, "/project")
            .unwrap()
            .records
            .len(),
        1
    );
}

#[test]
fn workspace_recents_are_bounded_and_do_not_repair_corrupt_storage() {
    use crate::navigation;

    let fixture = Fixture::new();
    navigation::save(&fixture.0, "/kept", "Keep Work", Vec::new()).unwrap();
    for tab in 0..15 {
        navigation::remember(&fixture.0, &format!("/recent/{tab}")).unwrap();
    }
    let entries = navigation::load(&fixture.0).unwrap();
    assert_eq!(entries.len(), 13);
    assert_eq!(entries[0].root, "/recent/14");
    assert!(entries.iter().any(|entry| entry.root == "/kept"));
    assert!(entries.iter().all(|entry| entry.root != "/recent/0"));
    let path = fixture.0.join("navigation.json");
    let invalid = br#"{"version":2,"entries":[]}"#;
    fs::write(&path, invalid).unwrap();
    assert!(navigation::remember(&fixture.0, "/new").is_err());
    assert_eq!(fs::read(path).unwrap(), invalid);
}

#[test]
fn attention_wire_keeps_the_review_target_separate_from_the_pane() {
    let payload = serde_json::json!({
        "token": "0".repeat(32),
        "reason": "Two checks passed",
        "review": {"worktree": "/tmp/worktree"}
    });
    let incorrect = Request::new(Selection::Attention, payload.to_string(), None);
    assert!(crate::attention::AttentionSignal::read(incorrect).is_err());
    let request = Request::new(Selection::Review, payload.to_string(), None);
    let signal = crate::attention::AttentionSignal::read(request).unwrap();
    assert_eq!(serde_json::to_value(signal).unwrap(), payload);
}

#[test]
fn a_review_can_only_attach_a_retained_diagnostic_from_its_named_checkout() {
    use crate::{context, ViewData};
    let fixture = Fixture::new();
    let target = fixture.0.join("target");
    fs::create_dir(&target).unwrap();
    let target = target.canonicalize().unwrap();
    assert!(Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .current_dir(&target)
        .status()
        .unwrap()
        .success());
    let worktree = target.to_str().unwrap();
    let snapshot = ViewData {
        title: "Saved diagnostic".into(),
        text: "original line".into(),
        tree: None,
    };
    let foreign = context::save_result(&fixture.0, "/other-checkout", &snapshot).unwrap();
    let saved = context::save_result(&fixture.0, worktree, &snapshot).unwrap();
    let mut review = context::ReviewHandoff {
        worktree: worktree.into(),
        diagnostic: Some(foreign),
    };
    assert!(review.check(&fixture.0).is_err());
    review.diagnostic = Some(saved);
    review.check(&fixture.0).unwrap();
    context::record_attention_with_review(
        &fixture.0,
        "/origin",
        "One test passed",
        None,
        Some(review),
    )
    .unwrap();
    let snapshot = context::snapshot(&fixture.0, "/origin").unwrap();
    let id = snapshot.records[0].id;
    assert!(snapshot.records[0].outstanding);
    assert_eq!(snapshot.review_diagnostics, [id]);
    let saved =
        context::review_view(&fixture.0, "/origin", id, context::ReviewAction::Diagnostic).unwrap();
    assert_eq!(saved.text, "original line");
    assert!(context::snapshot(&fixture.0, "/origin").unwrap().records[0].outstanding);
    context::change(&fixture.0, worktree, context::Action::Clear).unwrap();
    let updated = context::snapshot(&fixture.0, "/origin").unwrap();
    assert!(updated.records[0].outstanding && updated.review_diagnostics.is_empty());
    assert!(
        context::review_view(&fixture.0, "/origin", id, context::ReviewAction::Diagnostic).is_err()
    );
}

#[test]
fn workspace_attention_survives_navigation_changes_and_excludes_dismissed_requests() {
    use crate::context::{self, Action};
    let fixture = Fixture::new();
    context::record_attention(&fixture.0, "/first", "Look here", None).unwrap();
    context::record_attention(&fixture.0, "/second", "Another request", None).unwrap();
    crate::navigation::remember(&fixture.0, "/first").unwrap();
    crate::navigation::forget(&fixture.0, "/first").unwrap();
    let first = context::snapshot(&fixture.0, "/first").unwrap();
    context::change(&fixture.0, "/first", first.mark_reviewed()).unwrap();
    assert_eq!(
        context::attention_roots(&fixture.0).unwrap(),
        ["/first", "/second"]
    );
    context::change(
        &fixture.0,
        "/first",
        Action::DismissAttention {
            id: first.records[0].id,
        },
    )
    .unwrap();
    assert_eq!(context::attention_roots(&fixture.0).unwrap(), ["/second"]);
    fs::write(fixture.0.join("context.json"), b"bad context").unwrap();
    assert!(context::attention_roots(&fixture.0).is_err());
}

#[test]
fn context_checkpoint_does_not_review_later_publications_or_dismiss_attention() {
    use crate::context::{self, Action};
    let fixture = Fixture::new();
    let workspace = fixture.0.to_str().unwrap();
    let view = inspect(&Request::new(
        Selection::Json,
        r#"{"checks":2}"#.into(),
        None,
    ))
    .unwrap();
    context::record_attention(&fixture.0, workspace, "Review the checks", None).unwrap();
    let examined = context::snapshot(&fixture.0, workspace).unwrap();
    assert!(examined.checkpoint.is_none());
    let attention = examined.records[0].id;
    context::record_publication(&fixture.0, workspace, &view, None).unwrap();
    context::change(&fixture.0, workspace, examined.mark_reviewed()).unwrap();
    let reopened = context::snapshot(&fixture.0, workspace).unwrap();
    let checkpoint = reopened.checkpoint.unwrap();
    assert_eq!(checkpoint.through, attention);
    assert_eq!(
        reopened
            .records
            .iter()
            .filter(|row| row.id > checkpoint.through)
            .count(),
        1
    );
    assert!(reopened
        .records
        .iter()
        .any(|row| row.id == attention && row.outstanding));
    let publication = reopened.records[0].id;
    assert!(context::evidence(&fixture.0, "/another-workspace", publication).is_err());
    let retained = context::evidence(&fixture.0, workspace, publication).unwrap();
    assert_eq!(
        serde_json::to_value(retained).unwrap(),
        serde_json::to_value(view).unwrap()
    );
    context::change(
        &fixture.0,
        workspace,
        Action::DismissAttention { id: attention },
    )
    .unwrap();
    assert!(context::snapshot(&fixture.0, workspace)
        .unwrap()
        .records
        .iter()
        .all(|row| !row.outstanding));
}

#[test]
fn return_groups_put_attention_first_and_separate_new_publications_from_earlier_ones() {
    use crate::context::{self, Action, GroupKind, NoteKind};
    let fixture = Fixture::new();
    let workspace = "/return-groups";
    let view = |title: &str| crate::ViewData {
        title: title.into(),
        text: String::new(),
        tree: None,
    };
    assert!(context::snapshot(&fixture.0, workspace)
        .unwrap()
        .groups
        .is_empty());
    let latest =
        |fixture: &Fixture| context::snapshot(&fixture.0, workspace).unwrap().records[0].id;
    context::change(
        &fixture.0,
        workspace,
        Action::SaveNote {
            id: None,
            kind: NoteKind::Decision,
            text: "Keep the old flag".into(),
        },
    )
    .unwrap();
    let note = latest(&fixture);
    context::record_publication(&fixture.0, workspace, &view("Seen result"), None).unwrap();
    let seen = latest(&fixture);
    context::record_terminal_exit(&fixture.0, workspace, Some(1)).unwrap();
    let old_exit = latest(&fixture);
    context::record_attention(&fixture.0, workspace, "Settled", None).unwrap();
    let settled = latest(&fixture);
    context::change(
        &fixture.0,
        workspace,
        Action::DismissAttention { id: settled },
    )
    .unwrap();
    context::record_attention(&fixture.0, workspace, "Still waiting", None).unwrap();
    let waiting = latest(&fixture);
    let reviewed = context::snapshot(&fixture.0, workspace).unwrap();
    context::change(&fixture.0, workspace, reviewed.mark_reviewed()).unwrap();
    context::record_publication(&fixture.0, workspace, &view("New result"), None).unwrap();
    let new = latest(&fixture);
    context::record_terminal_exit(&fixture.0, workspace, Some(0)).unwrap();
    let new_exit = latest(&fixture);
    context::record_publication(&fixture.0, workspace, &view("Newest result"), None).unwrap();
    let newest = latest(&fixture);

    let groups: Vec<_> = context::snapshot(&fixture.0, workspace)
        .unwrap()
        .groups
        .into_iter()
        .map(|group| (group.kind, group.title, group.records))
        .collect();
    assert_eq!(
        groups,
        [
            (GroupKind::Attention, "Needs Attention", vec![waiting]),
            (
                GroupKind::NewPublications,
                "New Tool Publications",
                vec![newest, new]
            ),
            (
                GroupKind::TerminalExits,
                "Observed Terminal Exits",
                vec![new_exit]
            ),
            (GroupKind::Notes, "Notes", vec![note]),
            (
                GroupKind::EarlierPublications,
                "Earlier Tool Publications",
                vec![seen]
            ),
            (
                GroupKind::EarlierActivity,
                "Earlier Activity",
                vec![settled, old_exit]
            ),
        ]
    );
}

#[test]
fn context_keeps_individual_request_sources_and_does_not_treat_observed_exits_as_notes() {
    use crate::context::{self, Action, RecordKind, Source};
    let fixture = Fixture::new();
    let workspace = fixture.0.to_str().unwrap();
    let source = |receipt: char| Source {
        terminal: "a".repeat(32),
        receipt: Some(receipt.to_string().repeat(32)),
    };
    assert!(
        context::record_attention(&fixture.0, workspace, "Invalid source", Some(source('a')))
            .is_err()
    );
    for (reason, id) in [("First request", '1'), ("Replacement request", '2')] {
        context::record_attention(&fixture.0, workspace, reason, Some(source(id))).unwrap();
    }
    let records = context::snapshot(&fixture.0, workspace).unwrap().records;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].source.as_ref(), Some(&source('2')));
    assert_eq!(records[1].source.as_ref(), Some(&source('1')));
    context::change(
        &fixture.0,
        workspace,
        Action::DismissAttention { id: records[1].id },
    )
    .unwrap();
    context::record_terminal_exit(&fixture.0, workspace, Some(37)).unwrap();
    let records = context::snapshot(&fixture.0, workspace).unwrap().records;
    assert_eq!(records[0].kind, RecordKind::TerminalExit);
    assert_eq!(records[0].text, "Terminal process exited with status 37.");
    assert!(records[0].source.is_none() && !records[0].outstanding);
    assert!(records[1].outstanding && !records[2].outstanding);
    assert!(context::change(
        &fixture.0,
        workspace,
        Action::RemoveNote { id: records[0].id },
    )
    .is_err());
}

#[test]
fn context_edits_notes_without_rewriting_tool_records_or_corrupt_storage() {
    use crate::context::{self, Action, NoteKind, RecordKind};
    let fixture = Fixture::new();
    let workspace = fixture.0.to_str().unwrap();
    let note = |id, kind, text: &str| Action::SaveNote {
        id,
        kind,
        text: text.into(),
    };
    context::change(
        &fixture.0,
        workspace,
        note(None, NoteKind::Question, "Why did this change?"),
    )
    .unwrap();
    context::record_attention(&fixture.0, workspace, "Ready for review", None).unwrap();
    let opened = context::snapshot(&fixture.0, workspace).unwrap();
    let note_id = opened.records[1].id;
    assert!(context::change(
        &fixture.0,
        workspace,
        note(Some(opened.records[0].id), NoteKind::Note, "Overwrite")
    )
    .is_err());
    context::change(
        &fixture.0,
        workspace,
        note(Some(note_id), NoteKind::Decision, "Keep the old behavior"),
    )
    .unwrap();
    let reopened = context::snapshot(&fixture.0, workspace).unwrap();
    assert_eq!(reopened.records[1].kind, RecordKind::Decision);
    assert_eq!(reopened.records[1].text, "Keep the old behavior");
    context::change(&fixture.0, workspace, Action::RemoveNote { id: note_id }).unwrap();
    assert_eq!(
        context::snapshot(&fixture.0, workspace)
            .unwrap()
            .records
            .len(),
        1
    );
    context::change(&fixture.0, workspace, Action::Clear).unwrap();
    assert!(context::snapshot(&fixture.0, workspace)
        .unwrap()
        .records
        .is_empty());

    let path = fixture.0.join("context.json");
    fs::write(&path, b"{bad json").unwrap();
    assert!(context::record_attention(&fixture.0, workspace, "Do not replace", None).is_err());
    assert_eq!(fs::read(path).unwrap(), b"{bad json");
}

/// A hand-built `context.json`, so a test can start at the store's size limit.
#[derive(Default)]
struct ContextStore {
    through: u64,
    areas: std::collections::BTreeMap<
        String,
        (
            Vec<serde_json::Value>,
            serde_json::Map<String, serde_json::Value>,
        ),
    >,
}

impl ContextStore {
    fn add(&mut self, workspace: &str, kind: &str, text: &str, evidence: Option<&str>) -> u64 {
        self.through += 1;
        let (records, saved) = self.areas.entry(workspace.into()).or_default();
        records.push(serde_json::json!({
            "id": self.through,
            "timestamp": 1_700_000_000 + self.through,
            "kind": kind,
            "text": text,
            "outstanding": kind == "attention",
            "has_evidence": evidence.is_some(),
        }));
        if let Some(text) = evidence {
            saved.insert(
                self.through.to_string(),
                serde_json::json!({"title": "Saved", "text": text, "tree": null}),
            );
        }
        self.through
    }

    fn bytes(&self) -> Vec<u8> {
        let areas: serde_json::Map<_, _> = self
            .areas
            .iter()
            .map(|(root, (records, evidence))| {
                (
                    root.clone(),
                    serde_json::json!({
                        "checkpoint": null,
                        "records": records,
                        "evidence": evidence,
                        "history_trimmed": false,
                    }),
                )
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "through": self.through,
            "areas": areas,
        }))
        .unwrap()
    }

    /// Add `make` entries while the store stays this far below its limit.
    fn fill(&mut self, headroom: usize, mut make: impl FnMut(&mut Self, usize)) {
        let limit = crate::context::STORE_LIMIT - headroom;
        let (mut round, mut batch) = (0, 1);
        loop {
            // Add in shrinking batches; serializing after every entry is slow.
            let before = (self.through, self.areas.clone());
            let start = self.bytes().len();
            for _ in 0..batch {
                make(self, round);
                round += 1;
            }
            let size = self.bytes().len();
            if size >= limit {
                (self.through, self.areas) = before;
                round -= batch;
                if batch == 1 {
                    return;
                }
                batch = 1;
                continue;
            }
            let each = (size - start).div_ceil(batch).max(1);
            batch = ((limit - size) / each / 2).max(1);
        }
    }
}

#[test]
fn full_return_store_evicts_the_oldest_tool_publications_across_workspaces() {
    use crate::context::{self, Action, NoteKind, RecordKind};
    let fixture = Fixture::new();
    let workspaces: Vec<String> = (0..20).map(|index| format!("/old-{index:02}")).collect();
    let mut store = ContextStore::default();
    // Human notes and requests are older than every publication.
    for workspace in &workspaces {
        store.add(workspace, "note", "Keep this human note", None);
        store.add(workspace, "attention", "Still waiting for review", None);
    }
    // Reverse order puts the oldest publication in the last workspace.
    let evidence = "e".repeat(7000);
    store.fill(2048, |store, round| {
        let workspace = &workspaces[workspaces.len() - 1 - round % workspaces.len()];
        store.add(workspace, "publication", "Old result", Some(&evidence));
    });
    let before = store.bytes();
    assert!(before.len() + 8 * 1024 > context::STORE_LIMIT);
    fs::write(fixture.0.join("context.json"), &before).unwrap();
    let publications = |workspace: &str| {
        context::snapshot(&fixture.0, workspace)
            .unwrap()
            .records
            .into_iter()
            .filter(|record| record.kind == RecordKind::Publication)
            .map(|record| record.id)
            .collect::<Vec<_>>()
    };
    let old: Vec<u64> = {
        let mut ids: Vec<u64> = workspaces
            .iter()
            .flat_map(|root| publications(root))
            .collect();
        ids.sort_unstable();
        ids
    };

    let view = crate::ViewData {
        title: "New result".into(),
        text: "n".repeat(7900),
        tree: None,
    };
    context::record_publication(&fixture.0, "/new", &view, None).unwrap();
    let new = context::snapshot(&fixture.0, "/new").unwrap().records[0].id;
    assert_eq!(
        context::evidence(&fixture.0, "/new", new).unwrap().text,
        view.text
    );
    let kept: std::collections::BTreeSet<u64> = workspaces
        .iter()
        .flat_map(|root| publications(root))
        .collect();
    let evicted: Vec<u64> = old
        .iter()
        .copied()
        .filter(|id| !kept.contains(id))
        .collect();
    assert!(!evicted.is_empty() && evicted.len() <= 2, "{evicted:?}");
    assert_eq!(evicted, old[..evicted.len()], "Evicted newer results first");
    let first = workspaces.last().unwrap();
    assert!(context::evidence(&fixture.0, first, evicted[0]).is_err());
    assert!(
        context::snapshot(&fixture.0, first)
            .unwrap()
            .history_trimmed
    );
    assert!(
        !context::snapshot(&fixture.0, &workspaces[0])
            .unwrap()
            .history_trimmed
    );
    for workspace in &workspaces {
        let records = context::snapshot(&fixture.0, workspace).unwrap().records;
        assert!(records.iter().any(|record| record.kind == RecordKind::Note));
        assert!(records
            .iter()
            .any(|record| record.kind == RecordKind::Attention && record.outstanding));
    }
    assert!(
        fs::metadata(fixture.0.join("context.json")).unwrap().len() <= context::STORE_LIMIT as u64
    );

    // A human note is saved by evicting tool output, not refused.
    let note = "q".repeat(1000);
    context::change(
        &fixture.0,
        "/new",
        Action::SaveNote {
            id: None,
            kind: NoteKind::Question,
            text: note.clone(),
        },
    )
    .unwrap();
    assert!(context::snapshot(&fixture.0, "/new")
        .unwrap()
        .records
        .iter()
        .any(|record| record.text == note));
}

#[test]
fn full_return_store_refuses_only_when_notes_and_outstanding_attention_fill_it() {
    use crate::context::{self, Action, NoteKind};
    let fixture = Fixture::new();
    let mut store = ContextStore::default();
    let note = "h".repeat(1000);
    store.fill(1024, |store, round| {
        let workspace = format!("/notes-{:02}", round / 90);
        if round % 10 == 0 {
            store.add(&workspace, "attention", "Waiting for a person", None);
        } else {
            store.add(&workspace, "note", &note, None);
        }
    });
    let path = fixture.0.join("context.json");
    let before = store.bytes();
    fs::write(&path, &before).unwrap();
    let view = crate::ViewData {
        title: "Result".into(),
        text: "r".repeat(4000),
        tree: None,
    };
    // The only evictable entry would be the one being saved.
    let error = context::record_publication(&fixture.0, "/new", &view, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("notes and outstanding attention"), "{error}");
    assert!(context::change(
        &fixture.0,
        "/new",
        Action::SaveNote {
            id: None,
            kind: NoteKind::Note,
            text: note.clone(),
        },
    )
    .is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn context_compares_git_commits_without_claiming_continuous_observation() {
    use crate::context;
    let fixture = Fixture::new();
    let workspace = fixture.0.to_str().unwrap();
    let git = |args: &[&str]| {
        let git = crate::core::git_command(&fixture.0)
            .unwrap()
            .args(args)
            .output()
            .unwrap();
        assert!(
            git.status.success(),
            "{}",
            String::from_utf8_lossy(&git.stderr)
        );
        String::from_utf8(git.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    assert!(context::snapshot(&fixture.0, workspace)
        .unwrap()
        .revision
        .is_none());
    let commit = |message| {
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ]);
        git(&["rev-parse", "HEAD"])
    };
    let before = commit("before");
    let examined = context::snapshot(&fixture.0, workspace).unwrap();
    let after = commit("after");
    assert_eq!(examined.revision.as_deref(), Some(before.as_str()));
    context::change(&fixture.0, workspace, examined.mark_reviewed()).unwrap();
    let latest = context::snapshot(&fixture.0, workspace).unwrap();
    assert_eq!(
        latest.checkpoint.unwrap().revision.as_deref(),
        Some(before.as_str())
    );
    assert_eq!(latest.revision.as_deref(), Some(after.as_str()));
    assert!(latest.records.is_empty());
}

#[test]
fn return_compares_the_reviewed_worktree_counts_and_never_assumes_clean() {
    use crate::context::{self, WorktreeChanges};
    let fixture = Fixture::new();
    let root = fixture.0.join("checkout");
    fs::create_dir(&root).unwrap();
    let workspace = root.to_str().unwrap();
    let git = |args: &[&str]| {
        let output = crate::core::git_command(&root)
            .unwrap()
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let outside = context::snapshot(&fixture.0, fixture.0.to_str().unwrap()).unwrap();
    assert!(outside.changes.is_none());
    git(&["init", "-q"]);
    fs::write(root.join("tracked"), "staged").unwrap();
    git(&["add", "--", "tracked"]);
    fs::write(root.join("tracked"), "unstaged").unwrap();
    let reviewed = context::snapshot(&fixture.0, workspace).unwrap();
    assert!(reviewed.revision.is_none());
    assert_eq!(
        reviewed.changes,
        Some(WorktreeChanges {
            staged: 1,
            unstaged: 1,
            ..WorktreeChanges::default()
        })
    );

    fs::write(root.join("new"), "untracked after review").unwrap();
    context::change(&fixture.0, workspace, reviewed.mark_reviewed()).unwrap();
    let now = context::snapshot(&fixture.0, workspace).unwrap();
    assert_eq!(now.checkpoint.unwrap().changes.unwrap().untracked, 0);
    assert_eq!(now.changes.unwrap().untracked, 1);

    git(&["config", "filter.external.clean", "false"]);
    assert!(context::snapshot(&fixture.0, workspace)
        .unwrap()
        .changes
        .is_none());
}

#[test]
fn preferences_round_trip_and_preserve_invalid_files() {
    use crate::preferences::{Colors, Cursor, Preferences, Theme, FILE};
    let fixture = Fixture::new();
    assert_eq!(
        Preferences::load(&fixture.0).unwrap(),
        Preferences::default()
    );
    let customized = Preferences {
        theme: Theme::Light,
        line_spacing: 1.15,
        cursor: Cursor::Bar,
        colors: Some(Colors {
            foreground: Some("#171717".into()),
            ..Colors::default()
        }),
        font_family: Some("JetBrains Mono".into()),
        scrollback_lines: 200,
        shell: Some("/bin/sh".into()),
        lasting_unset: vec!["MY_SOCKET".into()],
        font_size: 16.0,
    };
    customized.save(&fixture.0).unwrap();
    assert_eq!(Preferences::load(&fixture.0).unwrap(), customized);
    let invalid_color = Preferences {
        colors: Some(Colors {
            background: Some("#xyzxyz".into()),
            ..Colors::default()
        }),
        ..customized.clone()
    };
    assert!(invalid_color.save(&fixture.0).is_err());
    assert_eq!(Preferences::load(&fixture.0).unwrap(), customized);
    let invalid = Preferences {
        shell: Some("/does-not-exist-kajo".into()),
        ..customized.clone()
    };
    assert!(invalid.save(&fixture.0).is_err());
    assert_eq!(Preferences::load(&fixture.0).unwrap(), customized);
    let path = fixture.0.join(FILE);
    let unsupported = br#"{"version":2,"terminal":{"theme":"dark"}}"#;
    fs::write(&path, unsupported).unwrap();
    assert!(Preferences::load(&fixture.0).is_err());
    assert!(Preferences::default().save(&fixture.0).is_err());
    assert_eq!(fs::read(path).unwrap(), unsupported);
}

#[test]
fn file_reference_reads_only_bounded_text_inside_its_worktree() {
    use crate::workbench::preview_file;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let tree = fixture.0.join("worktree");
    fs::create_dir(&tree).unwrap();
    let text = tree.join("code.txt");
    fs::write(&text, "first\nsecond\nthird\n").unwrap();
    let view = preview_file(&tree, Some("code.txt:2")).unwrap();
    assert!(view.title.ends_with("code.txt:2") && view.text.contains(">     2  second"));
    let diagnostic = preview_file(&tree, Some("code.txt:2:4")).unwrap();
    assert!(
        diagnostic.title.ends_with("code.txt:2:4") && diagnostic.text.contains(">     2  second")
    );
    assert!(preview_file(&tree, Some("code.txt:2:0")).is_err());
    assert!(preview_file(&tree, Some("code.txt:900")).is_err());
    fs::write(fixture.0.join("outside"), "do not preview").unwrap();
    symlink(fixture.0.join("outside"), tree.join("link")).unwrap();
    assert!(preview_file(&tree, Some("link")).is_err());
    assert!(preview_file(&tree, Some("../outside")).is_err());
    fs::write(tree.join("binary"), [0, 1]).unwrap();
    assert!(preview_file(&tree, Some("binary")).is_err());
    fs::write(tree.join("large"), vec![b'x'; 128 * 1024 + 1]).unwrap();
    assert!(preview_file(&tree, Some("large")).is_err());
    assert_eq!(
        preview_file(&text, None).unwrap().text,
        "first\nsecond\nthird\n"
    );
}

#[test]
fn workbench_tool_preserves_nonzero_exit_and_explicit_worktree() {
    use crate::workbench::ToolView;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&fixture.0)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let command = fixture.0.join("ohjaa");
    symlink("/usr/bin/false", &command).unwrap();
    let (view, code, cut) = ToolView::Ohjaa.read(&command, &fixture.0).unwrap();
    assert!(!cut);
    assert_eq!(code, Some(1));
    assert_eq!(view.title, "ohjaa brief --knowledge-only");
    assert!(view.text.contains("Exit: 1") && view.text.contains("Worktree: "));
    assert!(ToolView::Vessa.read(&command, &fixture.0).is_err());
}

#[test]
fn a_reviewed_registration_must_match_its_review() {
    use crate::plugin::{register_reviewed, text_manifest, Context};
    let fixture = Fixture::new();
    let reviewed = text_manifest(
        "example.echo",
        "Echo",
        "/bin/echo".into(),
        vec!["reviewed".into()],
        Context::None,
        false,
    );
    let stamp = reviewed.review_stamp();
    let mut changed = reviewed.clone();
    changed.arguments = vec!["changed".into()];
    let refused = register_reviewed(&fixture.0, changed, &stamp).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "The manifest or its program changed after you reviewed it. Import it again."
    );
    assert!(!fixture.0.join("plugins").exists());
    register_reviewed(&fixture.0, reviewed, &stamp).unwrap();
    assert!(fixture.0.join("plugins/example.echo.json").is_file());
}

#[test]
fn kajo_shows_at_most_three_pinned_commands_bundled_first() {
    use crate::plugin::{load, PINNED_LIMIT};
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    // A Kajo with its Git program beside it.
    let home = fixture.0.join("kajo");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("kajo-git"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(home.join("kajo-git"), fs::Permissions::from_mode(0o755)).unwrap();
    let data = fixture.0.join("data");
    fs::create_dir_all(data.join("plugins")).unwrap();
    for index in 0..4 {
        let id = format!("example.pinned{index}");
        let manifest = serde_json::json!({"version": 1, "id": id, "label": "Pinned",
            "executable": "/bin/cat", "commands": [{"id": "show", "label": "Show", "pinned": true}]});
        fs::write(
            data.join(format!("plugins/{id}.json")),
            manifest.to_string(),
        )
        .unwrap();
    }
    let loaded = load(&data, &home.join("kajo")).unwrap();
    assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
    let pinned: Vec<String> = loaded
        .plugins
        .iter()
        .flat_map(|plugin| {
            plugin
                .commands
                .iter()
                .filter(|command| command.pinned)
                .map(move |command| format!("{}.{}", plugin.id, command.id))
        })
        .collect();
    assert_eq!(PINNED_LIMIT, 3);
    assert_eq!(
        pinned,
        [
            "kajo.git.history",
            "example.pinned0.show",
            "example.pinned1.show"
        ]
    );
}

#[test]
fn kajo_finds_a_program_by_name_only_as_an_executable_file_in_an_absolute_folder() {
    use crate::plugin::find_in;
    use std::{os::unix::fs::PermissionsExt, path::Path};
    let fixture = Fixture::new();
    let (first, second) = (fixture.0.join("first"), fixture.0.join("second"));
    for folder in [&first, &second] {
        fs::create_dir(folder).unwrap();
    }
    // In the first folder sykli cannot run, and ohjaa is a folder.
    fs::write(first.join("sykli"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(first.join("sykli"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir(first.join("ohjaa")).unwrap();
    for name in ["sykli", "ohjaa"] {
        fs::write(second.join(name), "#!/bin/sh\n").unwrap();
        fs::set_permissions(second.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let folders = [PathBuf::from("relative"), first.clone(), second.clone()];
    assert_eq!(
        find_in(Path::new("sykli"), &folders),
        Some(second.join("sykli"))
    );
    assert_eq!(
        find_in(Path::new("ohjaa"), &folders),
        Some(second.join("ohjaa"))
    );
    assert_eq!(find_in(Path::new("vessa"), &folders), None);
    // A name with a slash, or one starting with a dot, is never looked up.
    assert_eq!(
        find_in(Path::new("second/sykli"), std::slice::from_ref(&fixture.0)),
        None
    );
    assert_eq!(find_in(Path::new("..sykli"), &folders), None);
    // An absolute path is used as it is, if it can run.
    assert_eq!(
        find_in(&second.join("sykli"), &[]),
        Some(second.join("sykli"))
    );
    assert_eq!(find_in(&first.join("sykli"), &[]), None);
}

#[test]
fn a_tool_that_times_out_is_stopped_with_the_processes_it_started() {
    use crate::workbench::{capture, Keep, Watch, PREVIEW_LIMIT};
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let pid_file = fixture.0.join("helper.pid");
    // Exercise the process group, not macOS's first launch of a new executable.
    let deadline = Instant::now() + Duration::from_millis(500);
    let result = capture(
        std::path::Path::new("/bin/sh"),
        &["-c", "/bin/sleep 30 &\necho $! > helper.pid\nwait"],
        &fixture.0,
        Keep::First,
        PREVIEW_LIMIT,
        Watch::Until(deadline),
    );
    assert_eq!(result.err().unwrap().to_string(), "The tool timed out.");
    let helper: libc::pid_t = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Stopped: gone, or a zombie its new parent has yet to reap.
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        let state = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &helper.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&state.stdout);
        state.trim().is_empty() || state.trim_start().starts_with('Z')
    });
    assert!(gone, "the tool's helper {helper} is still running");
}

#[test]
fn a_tool_runs_in_the_callers_process_group_unless_given_its_own() {
    use crate::workbench::{capture, Keep, Watch, PREVIEW_LIMIT};
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let tool = fixture.0.join("sykli");
    program::write(&tool, "#!/bin/sh\necho $$\n/bin/ps -o pgid= -p $$\n").unwrap();
    let ours = unsafe { libc::getpgrp() };
    for own in [false, true] {
        let watch = if own {
            Watch::Until(Instant::now() + Duration::from_secs(10))
        } else {
            Watch::Caller
        };
        let output = capture(&tool, &[], &fixture.0, Keep::First, PREVIEW_LIMIT, watch).unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let [pid, group]: [libc::pid_t; 2] = text
            .split_whitespace()
            .map(|word| word.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        // A plugin's tools stay in its group, which Kajo stops as one.
        let expected = if own { pid } else { ours };
        assert_eq!(group, expected, "own group: {own}");
    }
}

#[test]
fn vessa_warnings_stay_whole_above_a_cut_history() {
    use crate::workbench::ToolView;
    let fixture = Fixture::new();
    let history = fixture.0.join("usage.txt");
    let lines: String = (0..4000)
        .map(|day| format!("day {day:05} · {}\n", "x".repeat(60)))
        .collect();
    fs::write(&history, &lines).unwrap();
    // Like vessa: warnings on stderr first, then the history on stdout.
    let command = fixture.0.join("vessa");
    program::write(
        &command,
        format!(
            "#!/bin/sh\necho 'warning: 3 sessions could not be read' >&2\n/bin/cat '{}'\nexit 4\n",
            history.display()
        ),
    )
    .unwrap();
    let (view, code, cut) = ToolView::Vessa.read(&command, &fixture.0).unwrap();
    assert!(cut, "a history over 128 KiB was cut");
    let warning = view
        .text
        .find("warning: 3 sessions could not be read")
        .expect("the warning was cut");
    let cut = view
        .text
        .find("[Earlier output cut: showing the last 128 KiB]")
        .expect("the cut is stated");
    assert!(warning < cut, "the warning is not above the history");
    assert!(view
        .text
        .starts_with("Local recorded usage, grouped by UTC day\nExit: 4\n"));
    // The plugin turns exit 4 into its view's `partial`.
    assert_eq!(code, Some(4));
    assert!(view
        .text
        .contains(&format!("day 03999 · {}\n", "x".repeat(60))));
    assert!(!view.text.contains("day 00000 ·"));
}

#[test]
fn log_tail_keeps_diagnostics_after_carriage_return_progress() {
    let input = "progress\r".repeat(20_000) + "error\rfailed\nsummary\r\n";
    let tail = crate::workbench::log_tail(input.as_bytes()).unwrap();
    assert_eq!(
        tail,
        format!(
            "[Earlier output omitted]\n{}error\nfailed\nsummary\n",
            "progress\n".repeat(17)
        )
    );
}

#[test]
fn log_tail_marks_a_cut_line_but_keeps_a_whole_line_at_the_byte_boundary() {
    use crate::workbench;

    let tail = |s: &str| workbench::log_tail(s.as_bytes()).unwrap();
    let last = "é".repeat(workbench::PREVIEW_LIMIT / 2);
    let notice = "[Earlier output omitted]\n";
    assert_eq!(tail(&last), last);
    let prefix = "x".repeat(workbench::PREVIEW_LIMIT);
    assert_eq!(
        tail(&format!("{prefix}\n{last}")),
        format!("{notice}{last}")
    );
    let partial = tail(&format!("{last}z"));
    assert!(partial.starts_with(&format!("{notice}…é")));
    assert!(partial.ends_with('z'));
    assert!(!partial.contains('�'));
    let twenty = "line\n".repeat(20);
    assert_eq!(tail(&twenty), twenty);
    assert_eq!(tail(&format!("old\n{twenty}")), format!("{notice}{twenty}"));
}

#[test]
fn a_vessa_line_longer_than_the_limit_keeps_its_end_and_says_it_was_cut() {
    use crate::workbench::ToolView;
    for ending in ["\n", ""] {
        let fixture = Fixture::new();
        let history = fixture.0.join("usage.txt");
        let long = "y".repeat(200 * 1024);
        fs::write(
            &history,
            format!("day 00001 short\nday 00002 {long}z{ending}"),
        )
        .unwrap();
        let command = fixture.0.join("vessa");
        program::write(
            &command,
            format!("#!/bin/sh\n/bin/cat '{}'\n", history.display()),
        )
        .unwrap();
        let (view, _, _) = ToolView::Vessa.read(&command, &fixture.0).unwrap();
        let notice = "[Earlier output cut: showing the last 128 KiB, from inside its last line]\n…";
        let (_, kept) = view
            .text
            .split_once(notice)
            .expect("the cut inside the line is stated");
        assert!(
            kept.starts_with("yyyy") && kept.trim_end().ends_with("yz"),
            "{ending:?}"
        );
        assert!(
            kept.len() > 100 * 1024 && kept.len() <= 128 * 1024,
            "{}",
            kept.len()
        );
        assert!(!view.text.contains("day 00001"));
    }
}

#[test]
fn long_vessa_usage_keeps_the_newest_days_and_says_earlier_ones_were_cut() {
    use crate::workbench::ToolView;
    let fixture = Fixture::new();
    // Like `vessa stats --period day`: oldest day first, well over 128 KiB.
    let report = fixture.0.join("usage.txt");
    let lines: String = (0..4000)
        .map(|day| format!("day {day:05} · {}\n", "x".repeat(60)))
        .collect();
    assert!(lines.len() > 2 * 128 * 1024);
    fs::write(&report, &lines).unwrap();
    let command = fixture.0.join("vessa");
    program::write(
        &command,
        format!("#!/bin/sh\n/bin/cat '{}'\n", report.display()),
    )
    .unwrap();
    let (view, _, cut) = ToolView::Vessa.read(&command, &fixture.0).unwrap();
    assert!(cut);
    assert!(view.text.contains("day 03999 ·"), "the newest day was cut");
    assert!(!view.text.contains("day 00000 ·"));
    let notice = "[Earlier output cut: showing the last 128 KiB]";
    let (before, kept) = view.text.split_once(notice).expect("the cut is stated");
    assert!(before.contains("Exit: 0"));
    // The kept part starts on a whole line and ends with the report's last line.
    let kept = kept.trim_start_matches('\n');
    assert!(kept.starts_with("day "), "{}", &kept[..40]);
    assert!(kept.ends_with(&format!("day 03999 · {}\n", "x".repeat(60))));
    assert!(kept.len() <= 128 * 1024);
}

#[test]
fn failed_toimija_lookup_does_not_report_an_empty_complete_roster() {
    use crate::workbench::work_sessions;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&fixture.0)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let command = fixture.0.join("toimija");
    symlink("/usr/bin/false", &command).unwrap();
    let report = work_sessions(
        &command,
        &[
            fixture.0.to_string_lossy().into_owned(),
            fixture.0.join("missing").to_string_lossy().into_owned(),
        ],
    )
    .unwrap();
    assert!(report.partial && report.sessions.is_empty());
    assert_eq!(report.notices.len(), 2);
    assert!(report.notices[0].contains("Toimija exited with 1"));
    assert!(report.notices[1].contains("/missing:"));
}

/// `toimija sessions --json` as toimija 0.9 prints it (captured 2026-12-02,
/// with ids, paths and intents replaced): one session in this worktree, one
/// in another worktree of the clone, and one started outside any repository
/// whose scope names it.
const TOIMIJA_SESSIONS: &str = r#"{
  "sessions": [
    {"id": "1796000001-101", "pid": 101, "pid_start": 1796000001, "agent": ["codex", "--model", "x"],
     "worktree": "/work/kajo", "branch": "main", "head": "0123456789abcdef0123456789abcdef01234567",
     "intent": "Fix the parser", "scope": ["."], "started_at": 1796000001, "last_seen_at": 1796000100,
     "liveness": "active", "pid_check": "alive", "work": "main"}
  ],
  "warnings": [],
  "coverage": {"status": "available", "source": "session marker scan (.toimija/sessions/*/session.json)"},
  "elsewhere": [
    {"id": "1796000002-202", "pid": 202, "pid_start": 1796000002, "agent": ["claude"],
     "worktree": "/work/kajo-feature", "branch": "feature", "head": null,
     "intent": "Write the docs", "scope": ["."], "started_at": 1796000002, "last_seen_at": 1796000200,
     "liveness": "active", "pid_check": "alive", "work": "feature", "found": "worktree"},
    {"id": "1796000003-303", "pid": 303, "pid_start": 1796000003, "agent": ["claude"],
     "worktree": "/work", "branch": null, "head": null,
     "intent": "Review every repository", "scope": ["kajo", "/work/other"],
     "started_at": 1796000003, "last_seen_at": 1796000300,
     "liveness": "active", "pid_check": "alive", "found": "scope"}
  ]
}"#;

/// A fake `toimija` that prints `report` and exits with `code` in any directory.
fn fake_toimija(fixture: &Fixture, report: &str, code: i32) -> PathBuf {
    let report_path = fixture.0.join("toimija-report.json");
    fs::write(&report_path, report).unwrap();
    let command = fixture.0.join("bin").join("toimija");
    fs::create_dir_all(command.parent().unwrap()).unwrap();
    program::write(
        &command,
        format!(
            "#!/bin/sh\n/bin/cat '{}'\nexit {code}\n",
            report_path.display()
        ),
    )
    .unwrap();
    command
}

fn git_worktrees(fixture: &Fixture, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| {
            let path = fixture.0.join(name);
            fs::create_dir(&path).unwrap();
            assert!(Command::new("/usr/bin/git")
                .arg("-C")
                .arg(&path)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success());
            path.to_string_lossy().into_owned()
        })
        .collect()
}

#[test]
fn agent_sessions_include_toimija_elsewhere_once_each() {
    use crate::workbench::work_sessions;
    let fixture = Fixture::new();
    let command = fake_toimija(&fixture, TOIMIJA_SESSIONS, 0);
    // Each worktree's report lists the same three sessions: the roster has each once.
    let report = work_sessions(&command, &git_worktrees(&fixture, &["one", "two"])).unwrap();
    let ids: Vec<&str> = report.sessions.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["1796000003-303", "1796000002-202", "1796000001-101"]);
    assert!(!report.partial, "{:?}", report.notices);
    assert!(report.notices.is_empty(), "{:?}", report.notices);
    let scoped = &report.sessions[0];
    assert_eq!(scoped.worktree, "/work");
    assert_eq!(scoped.scope, ["kajo", "/work/other"]);
    // The launcher name is enough; its arguments are not forwarded.
    assert_eq!(report.sessions[2].agent, ["codex"]);
}

#[test]
fn agent_sessions_keep_what_parsed_when_toimijas_elsewhere_list_is_broken() {
    use crate::workbench::work_sessions;
    let report: serde_json::Value = serde_json::from_str(TOIMIJA_SESSIONS).unwrap();
    let unreadable =
        "Toimija gave no readable list of sessions in other worktrees or naming this one in scope";
    let mut one_bad = report["elsewhere"].clone();
    one_bad
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id": "broken"}));
    for (elsewhere, ids, reason) in [
        (serde_json::Value::Null, vec!["1796000001-101"], unreadable.to_string()),
        (serde_json::json!("many"), vec!["1796000001-101"], unreadable.to_string()),
        (
            one_bad,
            vec!["1796000003-303", "1796000002-202", "1796000001-101"],
            "1 of Toimija's sessions in other worktrees or naming this one in scope could not be read".into(),
        ),
    ] {
        let mut broken = report.clone();
        broken["elsewhere"] = elsewhere.clone();
        let fixture = Fixture::new();
        let command = fake_toimija(&fixture, &broken.to_string(), 0);
        let worktrees = git_worktrees(&fixture, &["one"]);
        let result = work_sessions(&command, &worktrees).unwrap();
        let listed: Vec<&str> = result.sessions.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(listed, ids, "{elsewhere}");
        assert!(result.partial, "{elsewhere}");
        assert_eq!(result.notices, [format!("{}: {reason}.", worktrees[0])], "{elsewhere}");
    }
}

#[test]
fn agent_sessions_show_what_toimija_writes_on_stderr() {
    use crate::workbench::work_sessions;
    for (code, lines) in [(0, 2), (4, 25)] {
        let fixture = Fixture::new();
        let report = fixture.0.join("report.json");
        fs::write(&report, TOIMIJA_SESSIONS).unwrap();
        let said: String = (1..=lines)
            .map(|line| format!("warning {line}: marker unreadable\n"))
            .collect();
        fs::write(fixture.0.join("said.txt"), &said).unwrap();
        let command = fixture.0.join("bin").join("toimija");
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        program::write(
            &command,
            format!(
                "#!/bin/sh\n/bin/cat '{}' >&2\n/bin/cat '{}'\nexit {code}\n",
                fixture.0.join("said.txt").display(),
                report.display()
            ),
        )
        .unwrap();
        let worktrees = git_worktrees(&fixture, &["one"]);
        let result = work_sessions(&command, &worktrees).unwrap();
        assert_eq!(result.sessions.len(), 3, "exit {code}");
        let at = &worktrees[0];
        let shown: Vec<String> = (1..=lines.min(20))
            .map(|line| format!("{at}: warning {line}: marker unreadable"))
            .collect();
        let stderr: Vec<&String> = result
            .notices
            .iter()
            .filter(|notice| notice.contains("warning "))
            .collect();
        assert_eq!(stderr, shown.iter().collect::<Vec<_>>(), "exit {code}");
        if lines > 20 {
            let more = format!("{at}: 5 more lines from Toimija's stderr not shown");
            assert!(result.notices.contains(&more), "{:?}", result.notices);
        }
        assert_eq!(result.partial, code == 4, "exit {code}");
    }
}

#[test]
fn agent_sessions_are_partial_when_toimija_says_coverage_is_partial() {
    use crate::workbench::work_sessions;
    let degraded = TOIMIJA_SESSIONS.replace(
        r#""status": "available", "source""#,
        r#""status": "degraded", "reason": "1 session marker could not be read", "source""#,
    );
    assert_ne!(degraded, TOIMIJA_SESSIONS);
    for (report, code, reason) in [
        (
            degraded.as_str(),
            0,
            "1 session marker could not be read (exit 0)",
        ),
        (TOIMIJA_SESSIONS, 4, "Coverage may be incomplete. (exit 4)"),
    ] {
        let fixture = Fixture::new();
        let command = fake_toimija(&fixture, report, code);
        let worktrees = git_worktrees(&fixture, &["one"]);
        let result = work_sessions(&command, &worktrees).unwrap();
        assert!(result.partial, "exit {code}");
        assert_eq!(result.sessions.len(), 3, "exit {code}");
        assert_eq!(result.notices, [format!("{}: {reason}", worktrees[0])]);
    }
}

#[test]
fn agent_launch_and_review_use_the_verified_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("worktree with spaces");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .args(["-c", "core.hooksPath=/dev/null", "-C"])
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-qb", "testing"]);
    fs::write(repo.join("checked.txt"), b"base\n").unwrap();
    git(&["add", "checked.txt"]);
    git(&[
        "-c",
        "user.name=Kajo",
        "-c",
        "user.email=kajo@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ]);
    fs::write(repo.join("checked.txt"), b"staged\n").unwrap();
    git(&["add", "checked.txt"]);
    fs::write(repo.join("checked.txt"), b"working\n").unwrap();
    fs::write(repo.join("untracked.txt"), b"not retained by Kajo\n").unwrap();
    let context = agent_context(&repo).unwrap();
    assert_eq!(context.branch, "testing");
    assert_eq!(
        context.worktree,
        repo.canonicalize().unwrap().to_str().unwrap()
    );
    let prompt = "--review $(literal)\nPreserve the second line.";
    let args = AgentTool::Codex.launch_args(&context, prompt).unwrap();
    assert_eq!(
        args,
        [
            "toimija".into(),
            "run".into(),
            format!("--scope={}", context.worktree),
            "--intent=--review $(literal)".into(),
            format!("--task={prompt}"),
            "--".into(),
            "codex".into(),
        ]
    );
    assert!(AgentTool::Claude.launch_args(&context, " ").is_err());
    assert!(AgentTool::Claude
        .launch_args(&context, &"x".repeat(4097))
        .is_err());
    let changes = worktree_changes(&repo).unwrap();
    assert!(changes.text.contains("+staged") && changes.text.contains("+working"));
    assert!(
        changes.text.contains("?? untracked.txt") && !changes.text.contains("not retained by Kajo")
    );
}

#[test]
fn listener_backs_off_and_keeps_serving_after_transient_accept_failures() {
    use std::{
        cell::RefCell,
        io::{self, BufRead, BufReader},
        time::Duration,
    };
    let (client, accepted) = UnixStream::pair().unwrap();
    let mut frame = serde_json::to_vec(&Request::new(Selection::Json, "[1]".into(), None)).unwrap();
    frame.push(b'\n');
    (&client).write_all(&frame).unwrap();
    let transient = [
        libc::EMFILE,
        libc::ENFILE,
        libc::ENOBUFS,
        libc::ENOMEM,
        libc::ECONNABORTED,
        libc::EAGAIN,
        libc::EINTR,
        libc::EMFILE,
        libc::EMFILE,
        libc::EMFILE,
        libc::EMFILE,
    ];
    let mut queue: Vec<io::Result<UnixStream>> = transient
        .iter()
        .map(|code| Err(io::Error::from_raw_os_error(*code)))
        .chain([
            Ok(accepted),
            Err(io::Error::from_raw_os_error(libc::EMFILE)),
            Err(io::Error::from_raw_os_error(libc::EBADF)),
        ])
        .collect();
    queue.reverse();
    let pauses = RefCell::new(Vec::new());
    let handled = AtomicUsize::new(0);
    let error = transport::serve_connections(
        || {
            queue
                .pop()
                .expect("the listener kept accepting after a fatal error")
        },
        |delay| pauses.borrow_mut().push(delay),
        |request| {
            handled.fetch_add(1, Ordering::SeqCst);
            inspect(&request).map(drop)
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("stopped accepting publications"), "{error}");
    assert!(queue.is_empty());
    assert_eq!(handled.load(Ordering::SeqCst), 1);
    let mut reply = String::new();
    BufReader::new(&client).read_line(&mut reply).unwrap();
    assert_eq!(reply, "{\"version\":1}\n");
    let pauses = pauses.into_inner();
    // Every transient failure except EINTR pauses; delays grow, cap, then reset.
    assert_eq!(pauses.len(), transient.len());
    assert!(pauses[..pauses.len() - 1]
        .windows(2)
        .all(|pair| pair[0] <= pair[1]));
    assert!(pauses[0] < pauses[5] && pauses[9] == Duration::from_secs(1));
    assert_eq!(pauses.last(), pauses.first());
}

#[test]
fn publisher_waits_past_one_frame_deadline_for_a_slow_inspection() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let server = Server::bind(&fixture.0).unwrap();
    // Longer than the 5 s frame deadline, shorter than a commit inspection may take.
    let slow = Duration::from_secs(6);
    assert!(
        slow < crate::INSPECTION_TIMEOUT && crate::INSPECTION_TIMEOUT < transport::REPLY_TIMEOUT
    );
    thread::spawn(move || {
        server.serve(|request| {
            thread::sleep(slow);
            inspect(&request).map(drop)
        })
    });
    let begun = Instant::now();
    transport::publish(&fixture.0, &Request::new(Selection::Json, "1".into(), None)).unwrap();
    assert!(begun.elapsed() >= slow);
}

#[test]
fn slow_publication_does_not_hold_up_others_and_workers_stay_bounded() {
    use std::{
        sync::{mpsc, Mutex},
        time::{Duration, Instant},
    };
    let fixture = Fixture::new();
    let server = Server::bind(&fixture.0).unwrap();
    let (started, starts) = mpsc::channel();
    let (release, releases) = mpsc::channel::<()>();
    let releases = Mutex::new(releases);
    thread::spawn(move || {
        server.serve(|request| {
            if request.value == "\"slow\"" {
                started.send(()).unwrap();
                let _ = releases
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30));
            }
            Ok(())
        })
    });
    let publish = |value: &str| {
        let directory = fixture.0.clone();
        let request = Request::new(Selection::Json, value.into(), None);
        thread::spawn(move || transport::publish(&directory, &request))
    };

    let first = publish("\"slow\"");
    starts.recv_timeout(Duration::from_secs(5)).unwrap();
    let begun = Instant::now();
    publish("\"fast\"").join().unwrap().unwrap();
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "A fast publication waited for a slow one"
    );

    let mut waiting = vec![first];
    for _ in 1..transport::WORKERS {
        // One at a time: a burst could overflow the listen backlog of four.
        waiting.push(publish("\"slow\""));
        starts.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    let queued = publish("\"slow\"");
    assert!(
        starts.recv_timeout(Duration::from_millis(500)).is_err(),
        "More requests ran at once than the worker bound"
    );
    release.send(()).unwrap();
    starts.recv_timeout(Duration::from_secs(5)).unwrap();
    waiting.push(queued);
    for _ in 1..waiting.len() {
        release.send(()).unwrap();
    }
    for publisher in waiting {
        publisher.join().unwrap().unwrap();
    }
}

/// A socket file with no listener behind it, as an exited app leaves one.
/// It is bound but never listens: a listener bound and dropped here could
/// still accept while a process forked by another test holds a copy.
fn stale_socket(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    // The descriptor is this function's own until it is closed below.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let bytes = path.as_os_str().as_bytes();
    assert!(bytes.len() < address.sun_path.len());
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let length = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as u8;
    }
    // bind reads a sockaddr_un of `length` bytes that lives on this stack.
    let bound = unsafe {
        libc::bind(
            fd,
            &address as *const libc::sockaddr_un as *const libc::sockaddr,
            length,
        )
    };
    let error = std::io::Error::last_os_error();
    unsafe { libc::close(fd) };
    assert_eq!(bound, 0, "{error}");
}

#[test]
fn opening_kajo_waits_until_its_socket_accepts_and_fails_if_it_never_does() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    let error = transport::wait_until_listening(&fixture.0, Duration::from_millis(200))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("did not start accepting publications"),
        "{error}"
    );
    // A socket left behind by an exited app is not a listener.
    stale_socket(&fixture.0.join("socket"));
    assert!(transport::wait_until_listening(&fixture.0, Duration::from_millis(200)).is_err());

    let directory = fixture.0.clone();
    let delay = Duration::from_millis(300);
    thread::spawn(move || {
        thread::sleep(delay);
        Server::bind(&directory).unwrap().serve(|_| Ok(()))
    });
    let begun = Instant::now();
    transport::wait_until_listening(&fixture.0, Duration::from_secs(5)).unwrap();
    assert!(begun.elapsed() >= delay);
    transport::publish(&fixture.0, &Request::new(Selection::Json, "1".into(), None)).unwrap();
}

#[test]
fn app_raises_its_open_file_limit_toward_the_hard_limit_without_lowering_it() {
    use transport::open_file_target;
    assert_eq!(open_file_target(256, libc::RLIM_INFINITY), Some(4096));
    assert_eq!(open_file_target(1024, 524_288), Some(4096));
    assert_eq!(open_file_target(256, 1000), Some(1000));
    assert_eq!(open_file_target(1000, 1000), None);
    assert_eq!(open_file_target(65_536, 524_288), None);
    let effective = transport::raise_open_file_limit().unwrap();
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0
    );
    assert_eq!(limit.rlim_cur, effective);
    assert!(effective >= limit.rlim_max.min(4096));
}

#[test]
fn review_changes_refuses_external_git_filters_before_running_git_status() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("filtered");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .args(["-c", "core.hooksPath=/dev/null", "-C"])
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    fs::write(repo.join("checked.txt"), b"base\n").unwrap();
    git(&["add", "checked.txt"]);
    git(&[
        "-c",
        "user.name=Kajo",
        "-c",
        "user.email=kajo@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ]);
    let marker = fixture.0.join("filter-ran");
    let filter = fixture.0.join("clean-filter");
    program::write(
        &filter,
        format!("#!/bin/sh\ntouch '{}'\nexec cat\n", marker.display()),
    )
    .unwrap();
    git(&["config", "filter.marker.clean", filter.to_str().unwrap()]);
    fs::write(repo.join(".gitattributes"), b"* filter=marker\n").unwrap();
    let restat = || {
        // Same size, new timestamps: Git must hash the file through its filter.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        fs::write(repo.join("checked.txt"), b"base\n").unwrap();
    };

    // `git status` alone, run the way Review Changes runs it, reaches the filter.
    restat();
    let status = crate::core::git_command(&repo)
        .unwrap()
        .args(["status", "--short", "--untracked-files=normal"])
        .output()
        .unwrap();
    assert!(status.status.success());
    assert!(marker.exists(), "Git status did not run the clean filter");
    fs::remove_file(&marker).unwrap();

    restat();
    let error = worktree_changes(&repo).unwrap_err().to_string();
    assert!(error.contains("external Git filters"), "{error}");
    assert!(!marker.exists(), "Review Changes ran a configured filter");

    git(&["config", "--unset", "filter.marker.clean"]);
    git(&["config", "filter.marker.process", filter.to_str().unwrap()]);
    restat();
    assert!(worktree_changes(&repo).is_err());
    assert!(!marker.exists(), "Review Changes ran a process filter");
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = PathBuf::from("/tmp").join(format!(
            "kajo-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn persists_project_identity_and_rejects_corruption() {
    let fixture = Fixture::new();
    let path = fixture.0.join("workspace.json");
    let mut workspace = Workspace::load(&path).unwrap();
    assert!(workspace.add_project("   ").is_err());
    let id = workspace.add_project(" workshop ").unwrap();
    workspace.save(&path).unwrap();
    let loaded = Workspace::load(&path).unwrap();
    assert_eq!(loaded.projects[0].id, id);
    assert_eq!(loaded.projects[0].name, "workshop");
    fs::write(&path, br#"{ "version": 2, "projects": [] }"#).unwrap();
    assert!(Workspace::load(&path).is_err());
    fs::write(&path, b"{").unwrap();
    assert!(Workspace::load(&path).is_err());
}

#[test]
fn bridge_refuses_unknown_keys_and_reports_a_panic_as_an_error() {
    use crate::bridge::{dispatch, respond};
    let call = |input: &str| respond(input.as_bytes(), dispatch);
    let error = |reply: serde_json::Value| reply["error"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        call(r#"{"operation":"plugin_cancel","ticket":"bridge-test"}"#),
        serde_json::json!({"value": true})
    );
    // A renamed Swift key must fail instead of being dropped.
    for input in [
        r#"{"operation":"plugin_cancel","ticket":"bridge-test","tickett":"x"}"#,
        r#"{"operation":"preview_file","path":"/tmp","referenc":"a.txt:2"}"#,
        r#"{"operation":"context_terminal_exit","root":"/tmp","exitCode":3}"#,
        r#"{"operation":"plugins","path":"/tmp"}"#,
    ] {
        let message = error(call(input));
        assert!(message.contains("unknown field"), "{input}: {message}");
    }
    let message = error(respond(
        br#"{"operation":"plugin_cancel","ticket":"bridge-test"}"#,
        |_| panic!("synthetic bridge panic"),
    ));
    assert!(message.contains("synthetic bridge panic"), "{message}");
    assert_eq!(
        call(r#"{"operation":"plugin_cancel","ticket":"after-panic"}"#),
        serde_json::json!({"value": true})
    );
}

#[test]
fn bridge_drives_the_deck_and_returns_the_tab_strip_with_every_reply() {
    use crate::bridge::{dispatch, respond};
    use serde_json::json;
    let call = |input: serde_json::Value| respond(input.to_string().as_bytes(), dispatch);
    let deck = |action: serde_json::Value| {
        let mut request = json!({"operation": "deck"});
        request["deck"] = action;
        let reply = call(request);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["value"].clone()
    };
    deck(json!({"action": "close_all"}));
    let opened = deck(
        json!({"action": "open", "open": {"directory": "/tmp/bridge-a", "worktree": null, "workspace": null, "agent": null, "split": null}}),
    );
    let first = opened["result"].as_u64().unwrap();
    let opened =
        deck(json!({"action": "open", "open": {"directory": "/tmp/bridge-b", "split": "stacked"}}));
    let second = opened["result"].as_u64().unwrap();
    assert_eq!(opened["view"]["active"], second);
    assert_eq!(opened["view"]["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(opened["view"]["tabs"][0]["title"], "bridge-a");
    assert_eq!(opened["view"]["tabs"][0]["split"], second);
    assert_eq!(opened["view"]["tabs"][0]["stacked"], true);
    // What SwiftUI reads while drawing comes with every view.
    assert_eq!(
        opened["view"]["panes"][1]["return_title"],
        "bridge-b (second pane)"
    );
    assert_eq!(
        opened["view"]["live_roots"],
        json!(["/tmp/bridge-b", "/tmp/bridge-a"])
    );

    let token = opened["view"]["panes"][1]["attention_token"]
        .as_str()
        .unwrap();
    let request = crate::attention::AttentionSignal::request(token, "Ready").unwrap();
    let noted = deck(json!({"action": "note_attention", "request": request, "receipt": "r1"}));
    assert_eq!(noted["result"]["workspace"], "/tmp/bridge-b");
    assert_eq!(noted["view"]["tabs"][0]["attention"], true);
    let next = deck(json!({"action": "next_attention"}));
    assert_eq!(next["result"]["pane"], second);
    assert_eq!(next["result"]["reason"], "Ready");
    assert_eq!(next["view"]["tabs"][0]["attention"], false);

    // A JSON client names each live shell's directory by pane.
    let layout = deck(json!({"action": "layout", "root": "/tmp/bridge-a",
        "directories": [{"pane": second, "directory": "/tmp/bridge-moved"}]}));
    assert_eq!(layout["result"][0]["directory"], "/tmp/bridge-a");
    assert_eq!(layout["result"][0]["split_directory"], "/tmp/bridge-moved");

    let closed = deck(json!({"action": "close", "pane": second}));
    assert_eq!(closed["result"], first);
    assert_eq!(closed["view"]["tabs"][0]["split"], serde_json::Value::Null);

    let reply = call(
        json!({"operation": "deck", "deck": {"action": "open", "open": {"directory": "relative"}}}),
    );
    assert_eq!(
        reply["error"],
        "The shell needs an absolute starting directory."
    );
    let reply = call(json!({"operation": "deck", "deck": {"action": "activate", "panee": 1}}));
    assert!(reply["error"].as_str().unwrap().contains("unknown field"));
    deck(json!({"action": "close_all"}));
}

#[test]
fn bridge_says_what_is_open_beside_the_terminals_with_every_reply() {
    use crate::bridge::{dispatch, respond};
    use serde_json::{json, Value};
    let call = |action: Value| {
        let request = json!({"operation": "side", "side": action});
        respond(request.to_string().as_bytes(), dispatch)
    };
    let side = |action: Value| {
        let reply = call(action);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["value"].clone()
    };
    let plugin = side(json!({"action": "open_plugin", "pane": null}));
    assert_eq!(plugin["open"], json!({"kind": "plugin", "origin": null}));
    let waits =
        side(json!({"action": "publish", "result": 7, "title": "JSON", "pane_token": null}));
    assert_eq!(waits["open"], plugin["open"]);
    assert_eq!(waits["opening"], plugin["opening"]);
    assert_eq!(waits["waiting"], 7);
    assert_eq!(
        waits["message"],
        "JSON received. Close the current view to see it."
    );
    let shown = side(json!({"action": "close"}));
    assert_eq!(shown["open"]["kind"], "result");
    assert_eq!(shown["open"]["result"], 7);
    assert_eq!(shown["waiting"], Value::Null);
    assert_eq!(shown["back"], Value::Null);
    assert_eq!(shown["message"], "Inspecting JSON.");
    let workshop = side(json!({"action": "open_workshop"}));
    assert_eq!(workshop["open"], json!({"kind": "workshop"}));
    // No such pane: there is nowhere to go back to.
    side(json!({"action": "show", "result": 8, "title": "File", "pane": 9_000_000}));
    let closed = side(json!({"action": "close"}));
    assert_eq!(closed["open"], Value::Null);
    assert_eq!(closed["back"], Value::Null);
    let reply = call(json!({"action": "close", "panee": 1}));
    assert!(reply["error"].as_str().unwrap().contains("unknown field"));
}

/// Points the core at a scratch data directory for one test at a time. No
/// other in-process test resolves locations, so the variable is safe while
/// the guards take turns.
struct DataDir {
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl DataDir {
    fn set(path: &std::path::Path) -> Self {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var("KAJO_DATA_DIR", path);
        Self { _turn: turn }
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        std::env::remove_var("KAJO_DATA_DIR");
    }
}

#[test]
fn bridge_serves_the_publication_socket_and_lets_the_desktop_answer_each_request() {
    use crate::bridge::{dispatch, respond};
    use serde_json::json;
    let fixture = Fixture::new();
    let _guard = DataDir::set(&fixture.0);
    let call = |transport: serde_json::Value| {
        respond(
            json!({"operation": "transport", "transport": transport})
                .to_string()
                .as_bytes(),
            dispatch,
        )
    };
    assert_eq!(
        call(json!({"action": "bind"})),
        json!({"value": transport::WORKERS})
    );
    let again = call(json!({"action": "bind"}));
    assert!(
        again["error"].as_str().unwrap().contains("already running"),
        "{again}"
    );
    assert_eq!(
        call(json!({"action": "next", "timeout_ms": 50})),
        json!({"value": null}),
        "nothing published yet"
    );

    let publish = |value: &str| {
        let directory = fixture.0.clone();
        let request = Request::new(Selection::Json, value.into(), None);
        thread::spawn(move || {
            call(json!({"action": "publish", "directory": directory, "request": request}))
        })
    };
    let accepted = publish("{\"ok\":true}");
    let next = call(json!({"action": "next", "timeout_ms": 5000}));
    let ticket = next["value"]["ticket"].as_u64().unwrap();
    assert_eq!(next["value"]["request"]["kind"], "json");
    assert_eq!(next["value"]["request"]["value"], "{\"ok\":true}");
    assert_eq!(
        call(json!({"action": "reply", "ticket": ticket, "error": null})),
        json!({"value": true})
    );
    assert_eq!(accepted.join().unwrap(), json!({"value": true}));

    let refused = publish("[]");
    let next = call(json!({"action": "next", "timeout_ms": 5000}));
    let ticket = next["value"]["ticket"].as_u64().unwrap();
    call(json!({"action": "reply", "ticket": ticket, "error": "No pane is active."}));
    assert_eq!(
        refused.join().unwrap(),
        json!({"error": "No pane is active."})
    );
    let stale = call(json!({"action": "reply", "ticket": ticket, "error": null}));
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .contains("no longer waiting"),
        "{stale}"
    );
}

#[test]
fn bridge_resolves_ranks_and_assigns_from_what_the_desktop_loaded() {
    use crate::bridge::{dispatch, respond};
    use crate::commands::Platform;
    use serde_json::json;
    let (find_label, commands_chord, reserved_error) = match Platform::current() {
        Platform::Mac => (
            "⇧⌘F",
            "primary+k",
            "⌘K is reserved for Commands. Choose another shortcut.",
        ),
        Platform::Linux => (
            "Ctrl+Shift+F",
            "primary+shift+k",
            "Ctrl+Shift+K is reserved for Commands. Choose another shortcut.",
        ),
    };
    // The desktop passes what it loaded; the registry never reads the disk here.
    let fixture = Fixture::new();
    let _guard = DataDir::set(&fixture.0);
    let loaded = json!({"builtin.new-shell": "", "builtin.find-in-terminal": "primary+shift+f"});
    let call = |commands: serde_json::Value| {
        let reply = respond(
            json!({"operation": "commands", "commands": commands})
                .to_string()
                .as_bytes(),
            dispatch,
        );
        assert!(reply.get("error").is_none(), "{reply}");
        reply["value"].clone()
    };
    let available = json!([
        "builtin.new-shell",
        "builtin.find-in-terminal",
        "builtin.next-attention"
    ]);

    let resolved = call(json!({
        "action": "resolve", "available": available, "manifests": [], "bindings": loaded,
    }));
    let ids: Vec<_> = resolved["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "builtin.new-shell",
            "builtin.find-in-terminal",
            "builtin.next-attention"
        ]
    );
    assert_eq!(resolved["entries"][1]["bindable"], true);
    assert_eq!(resolved["entries"][1]["shortcut"], find_label);
    let keys = &resolved["keys"];
    assert!(
        keys.get("builtin.new-shell").is_none(),
        "a cleared command has no keys: {keys}"
    );
    let find = &keys["builtin.find-in-terminal"][0];
    assert_eq!(find["label"], find_label);
    assert_eq!(find["stored"], "primary+shift+f");
    assert_eq!(find["gtk"], "<Control><Shift>f");
    assert_eq!(find["mac"]["key_equivalent"], "f");
    assert_eq!(
        keys["builtin.next-attention"][0]["stored"],
        "primary+shift+n"
    );
    assert_eq!(
        keys["builtin.next-attention"][0]["mac"]["key_equivalent"],
        "n"
    );
    assert!(resolved["hint"]
        .as_str()
        .is_some_and(|hint| !hint.is_empty()));
    assert_eq!(resolved["palette"]["stored"], commands_chord);
    let ranked = call(json!({
        "action": "rank", "query": "find",
        "rows": [
            {"index": 20, "title": "Next Match", "detail": "Find the next match"},
            {"index": 10, "title": "Find in Terminal", "detail": "Search scrollback"},
        ],
    }));
    assert_eq!(ranked, json!([10, 20]));

    let assignment = call(json!({"action": "assign", "available": available,
        "loaded": {"manifests": [], "bindings": loaded}, "id": "builtin.new-shell",
        "choice": {"choice": "set", "chord": "primary+shift+n"}}));
    assert_eq!(assignment["replaces"], "Next Attention");
    assert_eq!(assignment["bindings"]["builtin.next-attention"], "");
    assert_eq!(
        assignment["bindings"]["builtin.new-shell"],
        "primary+shift+n"
    );
    let reply = respond(
        json!({"operation": "commands", "commands": {"action": "assign", "available": available,
            "loaded": {"manifests": [], "bindings": loaded},
            "id": "builtin.new-shell", "choice": {"choice": "set", "chord": commands_chord}}})
        .to_string()
        .as_bytes(),
        dispatch,
    );
    assert_eq!(reply["error"], reserved_error, "{reply}");

    // Describe reads the same loaded snapshot: a cleared command says how
    // to bring its default back.
    let help = call(json!({"action": "describe", "available": available,
        "loaded": {"manifests": [], "bindings": loaded}, "id": "builtin.new-shell"}));
    assert_eq!(help["title"], "New Shell");
    let text = help["text"].as_str().unwrap();
    assert!(text.contains("\nFrom: Kajo itself\n"), "{text}");
    assert!(text.contains("\nShortcut: none\n"), "{text}");
    assert!(
        text.contains("Its shortcut was removed; Use Default brings back"),
        "{text}"
    );
    let reply = respond(
        json!({"operation": "commands", "commands": {"action": "describe", "available": available,
            "loaded": {"manifests": [], "bindings": loaded}, "id": "builtin.missing"}})
        .to_string()
        .as_bytes(),
        dispatch,
    );
    assert_eq!(reply["error"], "That command is not available.", "{reply}");
}

#[test]
fn bridge_edits_builtin_bindings_with_a_broken_plugin_file() {
    use crate::bridge::{dispatch, respond};
    use serde_json::json;

    let fixture = Fixture::new();
    let _guard = DataDir::set(&fixture.0);
    // A broken manifest in the plugins folder.
    fs::create_dir(fixture.0.join("plugins")).unwrap();
    let config = fixture.0.join("plugins/broken.json");
    fs::write(&config, b"{").unwrap();
    let call = |request: serde_json::Value| respond(request.to_string().as_bytes(), dispatch);
    let bindings = json!({"builtin.find-in-terminal": "primary+shift+j"});
    let binding_file = fixture.0.join("shortcuts.json");
    fs::write(&binding_file, bindings.to_string()).unwrap();

    let reply = call(json!({"operation": "commands", "commands": {
        "action": "assign", "available": ["builtin.new-shell", "builtin.find-in-terminal"],
        "loaded": {"manifests": [], "bindings": bindings},
        "id": "builtin.new-shell", "choice": {"choice": "clear"}
    }}));
    let proposed = json!({"builtin.find-in-terminal": "primary+shift+j", "builtin.new-shell": ""});
    assert_eq!(reply["value"]["bindings"], proposed, "{reply}");
    let saved = call(json!({
        "operation": "save_bindings", "bindings": proposed, "previous_bindings": bindings
    }));
    assert_eq!(saved["value"], true, "{saved}");
    assert_eq!(fs::read(&config).unwrap(), b"{");
    assert_eq!(
        call(json!({"operation": "load_bindings"}))["value"],
        proposed
    );

    let changed = call(json!({
        "operation": "save_bindings", "bindings": bindings, "previous_bindings": bindings
    }));
    assert!(
        changed["error"]
            .as_str()
            .unwrap()
            .contains("changed on disk"),
        "{changed}"
    );
    assert_eq!(
        call(json!({"operation": "load_bindings"}))["value"],
        proposed
    );

    fs::write(&binding_file, b"{").unwrap();
    let corrupt = call(json!({
        "operation": "save_bindings", "bindings": bindings, "previous_bindings": proposed
    }));
    assert!(corrupt["error"].is_string(), "{corrupt}");
    assert_eq!(fs::read(&binding_file).unwrap(), b"{");
}

#[test]
fn json_inspector_keeps_member_order_and_shows_every_duplicate_key() {
    let tree = |json: &str| {
        inspect(&Request::new(Selection::Json, json.into(), None)).map(|view| view.tree.unwrap())
    };
    let root = tree(r#"{"zeta":1,"alpha":{"b":2,"a":3},"zeta":"second","mid":null}"#).unwrap();
    assert_eq!(root.value, "Object (4)");
    let members: Vec<_> = root
        .children
        .iter()
        .map(|child| (child.key.as_str(), child.value.as_str()))
        .collect();
    assert_eq!(
        members,
        [
            ("zeta (duplicate key)", "1"),
            ("alpha", "Object (2)"),
            ("zeta (duplicate key)", "second"),
            ("mid", "null"),
        ]
    );
    let nested: Vec<_> = root.children[1]
        .children
        .iter()
        .map(|child| child.key.as_str())
        .collect();
    assert_eq!(nested, ["b", "a"]);
    // Equal keys in different objects are not duplicates.
    let separate = tree(r#"[{"id":1},{"id":2}]"#).unwrap();
    assert!(separate
        .children
        .iter()
        .all(|item| item.children[0].key == "id"));
    let many = format!(
        "{{{}}}",
        (0..10_000)
            .map(|index| format!("\"k\":{index}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(tree(&many).is_err());
}

#[test]
fn unavailable_paths_and_invalid_json_fail_without_default_data() {
    let result = inspect(&Request::new(
        Selection::Json,
        r#"{"payload":[42,true,null]}"#.into(),
        None,
    ))
    .unwrap();
    let root = result.tree.unwrap();
    assert_eq!(
        root.children[0]
            .children
            .iter()
            .map(|child| child.value.as_str())
            .collect::<Vec<_>>(),
        ["42", "true", "null"]
    );
    let integer = "123456789012345678901234567890";
    assert_eq!(
        inspect(&Request::new(Selection::Json, integer.into(), None))
            .unwrap()
            .tree
            .unwrap()
            .value,
        integer
    );
    let object = inspect(&Request::new(
        Selection::Json,
        r#"{"$serde_json::private::Number":"99"}"#.into(),
        None,
    ))
    .unwrap()
    .tree
    .unwrap();
    assert_eq!(object.children[0].key, "$serde_json::private::Number");
    assert_eq!(object.children[0].value, "99");
    for json in [
        String::from("{"),
        format!("{}0{}", "[".repeat(65), "]".repeat(65)),
        format!("[{}0]", "0,".repeat(10_000)),
    ] {
        assert!(inspect(&Request::new(Selection::Json, json, None)).is_err());
    }
    assert!(inspect(&Request::new(Selection::Path, "relative.txt".into(), None)).is_err());
    assert!(inspect(&Request {
        version: VERSION + 1,
        kind: Selection::Json,
        value: "null".into(),
        directory: None,
        pane: None,
    })
    .is_err());
}

#[test]
fn real_socket_authenticates_applies_and_rejects_bad_publications() {
    let fixture = Fixture::new();
    let server = Server::bind(&fixture.0).unwrap();
    assert!(Server::bind(&fixture.0).is_err());
    let (installed, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        server
            .serve(|request| {
                let view = inspect(&request)?;
                installed.send(view).unwrap();
                Ok(())
            })
            .unwrap()
    });
    transport::publish(
        &fixture.0,
        &Request::new(Selection::Json, "[\n42\n]".into(), None),
    )
    .unwrap();
    assert_eq!(
        received.recv().unwrap().tree.unwrap().children[0].value,
        "42"
    );
    assert!(
        transport::publish(&fixture.0, &Request::new(Selection::Json, "{".into(), None)).is_err()
    );
    assert!(received.try_recv().is_err());

    let mut disconnected = UnixStream::connect(fixture.0.join("socket")).unwrap();
    disconnected.write_all(b"{").unwrap();
    drop(disconnected);
    transport::publish(
        &fixture.0,
        &Request::new(Selection::Json, "true".into(), None),
    )
    .unwrap();
}

#[test]
fn saving_the_macos_settings_keeps_the_variables_that_it_has_no_field_for() {
    use crate::bridge::{dispatch, respond};
    use crate::preferences::Preferences;
    use serde_json::json;
    let fixture = Fixture::new();
    let _data = DataDir::set(&fixture.0);
    let before = Preferences {
        lasting_unset: vec!["MY_SOCKET".into()],
        ..Preferences::default()
    };
    before.save(&fixture.0).unwrap();
    let request =
        json!({"operation": "save_preferences", "preferences": {"font_size": 17, "theme": "dark"}});
    let reply = respond(request.to_string().as_bytes(), dispatch);
    assert!(reply.get("error").is_none(), "{reply}");
    let after = Preferences::load(&fixture.0).unwrap();
    assert_eq!(after.font_size, 17.0);
    assert_eq!(after.lasting_unset, before.lasting_unset);
}
