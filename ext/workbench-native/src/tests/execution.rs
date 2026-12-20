use super::*;

#[test]
fn candidate_on_dirty_tree_preserves_local_work() -> Result<()> {
    let mut h = Repository::new()?;
    h.release.store(true, Ordering::Release);
    let root = Path::new(&h.root).to_owned();
    fs::write(root.join("base"), "local edit")?;
    h.discuss(decision("execute", json!([spec("new")])))?;
    h.wait_state("artifact_ready")?;
    assert!(h.action("merge", None).is_err());
    h.action("apply", None)?;
    let snap = h.wait_state("applied")?;
    assert!(snap["spaces"].as_array().expect("spaces").is_empty());
    assert_eq!(
        git(&root, &["worktree", "list", "--porcelain"])?
            .matches("worktree ")
            .count(),
        1
    );
    assert_eq!(fs::read_to_string(root.join("base"))?, "local edit");
    assert!(root.join("new").is_file());
    assert_eq!(git(&root, &["rev-list", "--count", "HEAD"])?, "1");
    Ok(())
}

#[test]
fn apply_preserves_the_index_and_rejects_conflicts_before_writing() -> Result<()> {
    let h = Repository::new()?;
    let root = Path::new(&h.root);
    let original = "one\n2\n3\n4\n5\n6\n7\n8\n9\nten\n";
    let path = root.join("data");
    fs::write(&path, original)?;
    git(root, &["add", "data"])?;
    git(root, &["commit", "-m", "seed"])?;
    let base = git(root, &["rev-parse", "HEAD"])?;
    git(root, &["switch", "-c", "candidate"])?;
    fs::write(&path, original.replace("one", "candidate"))?;
    git(root, &["commit", "-am", "edit"])?;
    let sha = git(root, &["rev-parse", "HEAD"])?;
    git(root, &["switch", "main"])?;
    fs::write(&path, original.replace("ten", "staged"))?;
    git(root, &["add", "data"])?;
    let index = git(root, &["write-tree"])?;
    let dirty = original.replace("ten", "unstaged");
    fs::write(&path, &dirty)?;
    crate::project::apply(root, &base, &sha)?;
    assert_eq!(git(root, &["write-tree"])?, index);
    assert_eq!(
        fs::read_to_string(&path)?.replace("\r\n", "\n"),
        dirty.replace("one", "candidate")
    );
    let conflict = dirty.replace("one", "conflicting");
    fs::write(&path, &conflict)?;
    assert!(crate::project::apply(root, &base, &sha).is_err());
    assert_eq!(fs::read_to_string(&path)?, conflict);
    assert_eq!(git(root, &["write-tree"])?, index);
    Ok(())
}
