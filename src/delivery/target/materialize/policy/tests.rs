use super::*;
use crate::delivery::target::materialize::{scope, tests::folders};
use std::{fs, os::unix::fs::PermissionsExt};

fn added(path: &str) -> Change {
    Change {
        path: path.into(),
        previous_path: None,
        old_mode: "000000".into(),
        new_mode: "100644".into(),
        before: None,
        after: Some("a".repeat(40)),
    }
}

#[test]
fn only_the_exact_installed_addition_stays_out_of_task_edits() -> Result<()> {
    let (_scratch, root, _) = folders()?;
    let guide = added("AGENTS.md");
    let task = added("review.txt");
    let path = root.join(&guide.path);
    let bytes = b"Reviewed instructions";
    fs::write(&path, bytes)?;
    let hash = delivery::digest(bytes);
    let saved = SnapshotEntry {
        path: guide.path.clone(),
        kind: "file".into(),
        hash: Some(hash.clone()),
        mode: Proof::read(&path)?.mode,
        bytes: bytes.len() as u64,
        symlink_target: None,
        deleted: false,
    };
    let read = || Addition::read(&root, &guide, &hash, &saved);
    let overlay = Overlay(BTreeMap::from([(guide.path.clone(), read()?)]));
    let overlay: Overlay = serde_json::from_value(serde_json::to_value(&overlay)?)?;
    let changes = [guide.clone(), task.clone()];
    let edits = overlay.task_changes(&changes)?;
    assert_eq!(edits, [task]);
    assert_eq!(scope(&edits, &Default::default())?.len(), 1);
    assert!(scope(&changes, &Default::default()).is_err());
    assert!(scope(&[added(".agents/extra")], &Default::default()).is_err());
    assert!(overlay.task_changes(&edits).is_err());
    assert!(overlay
        .task_changes(&[guide.clone(), added("agents.md")])
        .is_err());
    let mut changed = guide.clone();
    changed.after = Some("b".repeat(40));
    assert!(overlay.task_changes(&[changed]).is_err());

    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    assert!(read().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(saved.mode))?;
    fs::write(&path, "Different instructions")?;
    assert!(read().is_err());
    fs::rename(&path, root.join("kept"))?;
    fs::write(&path, bytes)?;
    assert!(read()? != overlay.0[&guide.path]);
    Ok(())
}

#[test]
fn a_policy_edit_or_rename_cannot_be_hidden_by_the_final_addition() {
    let guide = added(".agents/skills/example/SKILL.md");
    let mut edit = guide.clone();
    edit.old_mode = "100644".into();
    edit.before = Some("b".repeat(40));
    let mut moved = added("moved.md");
    moved.previous_path = Some(guide.path.clone());
    assert!(single_addition(&guide, [&guide].into_iter()));
    assert!(!single_addition(&guide, [&guide, &edit].into_iter()));
    assert!(!single_addition(&guide, [&moved, &guide].into_iter()));
    assert!(!replay_path(".git/config"));
    assert!(!replay_path(".agents/.gitattributes"));
}
