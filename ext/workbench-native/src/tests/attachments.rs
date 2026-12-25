use super::*;

fn tiny_png_bytes() -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(2, 2, image::Rgb([12, 34, 56]))
        .write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[test]
fn remote_discuss_clones_reused_repo_files_with_mixed_uploads_and_auth() -> Result<()> {
    use crate::remote_storage::{Device, request};
    use base64::{Engine, engine::general_purpose::STANDARD};

    let h = Repository::new()?;
    confirm_test_devices(&h.st)?;
    let png = tiny_png_bytes()?;

    // Create a second repo for cross-repo checks.
    let repo2_dir = h._tmp.path().join("remote-repo2");
    fs::create_dir(&repo2_dir)?;
    git(&repo2_dir, &["init", "-b", "main"])?;
    git(&repo2_dir, &["config", "user.useConfigOnly", "true"])?;
    git(&repo2_dir, &["config", "user.name", ""])?;
    git(&repo2_dir, &["config", "user.email", ""])?;
    fs::write(repo2_dir.join("base"), "base")?;
    git(&repo2_dir, &["add", "."])?;
    git(&repo2_dir, &["commit", "-m", "base"])?;
    let opened2 = repo::request(&h.st, "/open", &json!({"path": repo2_dir}))?;
    let root2 = field(&opened2["repo"], "root")?.to_owned();

    // Upload initial text + image from phone and create s1.
    let up_txt = request(
        &h.st,
        &PHONE,
        "/attachments/upload",
        json!({"name": "a.txt", "mime": "text/plain", "data": STANDARD.encode("hello remote")}),
    )?;
    let up_img = request(
        &h.st,
        &PHONE,
        "/attachments/upload",
        json!({"name": "pic.png", "mime": "image/png", "data": STANDARD.encode(&png)}),
    )?;
    h.answers.lock().unwrap().push(decision("reply", json!([])));
    let created = request(
        &h.st,
        &PHONE,
        "/coordinator",
        json!({
            "root": h.root,
            "action": "discuss",
            "agents": mixed_agents(),
            "text": "初始远程消息",
            "attachments": [field(&up_txt, "handle")?, field(&up_img, "handle")?],
            "id": id(),
        }),
    )?;
    let s1 = field(&created, "requirement")?.to_owned();
    h.st.drain(&s1);

    // Create s2 in same repo and s_repo2 in repo2.
    h.answers.lock().unwrap().push(decision("reply", json!([])));
    let s2 = field(
        &request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({
                "root": h.root,
                "action": "discuss",
                "agents": mixed_agents(),
                "text": "同仓另一会话",
                "id": id(),
            }),
        )?,
        "requirement",
    )?
    .to_owned();
    h.st.drain(&s2);

    h.answers.lock().unwrap().push(decision("reply", json!([])));
    let s_repo2 = field(
        &request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({
                "root": root2,
                "action": "discuss",
                "agents": mixed_agents(),
                "text": "另一仓库会话",
                "id": id(),
            }),
        )?,
        "requirement",
    )?
    .to_owned();
    h.st.drain(&s_repo2);

    // Extract original repo-file paths from s1's first message.
    let msg1 = &created["messages"][0];
    let msg1_id = msg1["id"].as_i64().context("msg1 id")?;
    let msg1_raw = field(msg1, "attachments")?.to_owned();
    let msg1_meta: Vec<Value> = serde_json::from_str(&msg1_raw)?;
    let rf_txt = field(&msg1_meta[0], "path")?.to_owned();
    let rf_img = field(&msg1_meta[1], "path")?.to_owned();

    // Register personal owner_pc device and create an unregistered device handle for auth checks.
    h.st.read(|db| {
        db.execute(
            "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at)
             VALUES('owner-pc-1','OwnerPC','owner-k','owner_pc',1,1)",
            [],
        )?;
        Ok(())
    })?;
    let owner_pc = Device {
        id: "owner-pc-1",
        public_key: "owner-k",
    };
    let unreg_dev = Device {
        id: "unreg-dev",
        public_key: "unreg-k",
    };

    // 1. Mixed upload + reused repo-file in s1 from phone.
    let up_new = request(
        &h.st,
        &PHONE,
        "/attachments/upload",
        json!({"name": "extra.txt", "mime": "text/plain", "data": STANDARD.encode("extra payload")}),
    )?;
    let h_new = field(&up_new, "handle")?.to_owned();
    let staged_new = h.st.dir.join("uploaded-files").join(&h_new);
    assert!(staged_new.is_file());

    h.answers.lock().unwrap().push(decision("reply", json!([])));
    let mixed = request(
        &h.st,
        &PHONE,
        "/coordinator",
        json!({
            "root": h.root,
            "requirement": s1,
            "action": "discuss",
            "text": "远程混发复用",
            "attachments": [&rf_txt, &h_new, &rf_img],
            "id": "remote-mixed-stable",
        }),
    )?;
    h.st.drain(&s1);
    assert!(!staged_new.exists());

    // Idempotent replay with the same request id still succeeds.
    let replayed = request(
        &h.st,
        &PHONE,
        "/coordinator",
        json!({
            "root": h.root,
            "requirement": s1,
            "action": "discuss",
            "text": "远程混发复用",
            "attachments": [&rf_txt, &h_new, &rf_img],
            "id": "remote-mixed-stable",
        }),
    )?;
    assert_eq!(replayed["requirement"], s1);

    let mixed_msg = mixed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["content"] == "远程混发复用")
        .context("mixed message missing")?;
    let mixed_msg_id = mixed_msg["id"].as_i64().context("mixed msg id")?;
    let mixed_meta: Vec<Value> = serde_json::from_str(field(mixed_msg, "attachments")?)?;
    assert_eq!(mixed_meta.len(), 3);
    assert_ne!(field(&mixed_meta[0], "path")?, rf_txt.as_str());
    assert_eq!(mixed_meta[0]["name"], "a.txt");
    assert_eq!(mixed_meta[1]["name"], "extra.txt");
    assert_ne!(field(&mixed_meta[2], "path")?, rf_img.as_str());
    assert_eq!(mixed_meta[2]["name"], "pic.png");
    assert_eq!(mixed_meta[2]["bytes"], png.len() as i64);

    // Original message attachments untouched and cloned rows belong to mixed_msg_id.
    h.st.read(|db| {
        let current_msg1_att: String = db.query_row(
            "SELECT attachments FROM messages WHERE id=?",
            [msg1_id],
            |r| r.get(0),
        )?;
        assert_eq!(current_msg1_att, msg1_raw);
        let cloned_count: i64 = db.query_row(
            "SELECT count(*) FROM message_files WHERE message=?",
            [mixed_msg_id],
            |r| r.get(0),
        )?;
        assert_eq!(cloned_count, 3);
        Ok(())
    })?;

    // 2. Paired owner_pc is allowed to reuse s1's repo-file in s1.
    h.answers.lock().unwrap().push(decision("reply", json!([])));
    request(
        &h.st,
        &owner_pc,
        "/coordinator",
        json!({
            "root": h.root,
            "requirement": s1,
            "action": "discuss",
            "text": "自有PC复用",
            "attachments": [&rf_txt],
            "id": id(),
        }),
    )?;
    h.st.drain(&s1);

    // 3. Authorization & cross-session/repo rejections.
    // Unregistered device cannot discuss/reuse.
    assert!(
        request(
            &h.st,
            &unreg_dev,
            "/coordinator",
            json!({"root": h.root, "requirement": s1, "action": "discuss", "text": "no", "attachments": [&rf_txt]}),
        )
        .is_err()
    );
    // Paired phone still cannot cross-session, cross-repo, or new-session reuse.
    assert!(
        request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({"root": h.root, "requirement": s2, "action": "discuss", "text": "no", "attachments": [&rf_txt]}),
        )
        .is_err()
    );
    assert!(
        request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({"root": root2, "requirement": s_repo2, "action": "discuss", "text": "no", "attachments": [&rf_txt]}),
        )
        .is_err()
    );
    assert!(
        request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({"root": h.root, "action": "discuss", "agents": mixed_agents(), "text": "no", "attachments": [&rf_txt]}),
        )
        .is_err()
    );

    // 4. Rollback preserves staged upload if mixed with an invalid repo-file.
    let up_rb = request(
        &h.st,
        &PHONE,
        "/attachments/upload",
        json!({"name": "keep.txt", "mime": "text/plain", "data": STANDARD.encode("keep me")}),
    )?;
    let h_rb = field(&up_rb, "handle")?.to_owned();
    let staged_rb = h.st.dir.join("uploaded-files").join(&h_rb);
    assert!(
        request(
            &h.st,
            &PHONE,
            "/coordinator",
            json!({
                "root": h.root,
                "requirement": s1,
                "action": "discuss",
                "text": "部分失败回滚",
                "attachments": [&h_rb, "repo-file:missing-id"],
                "id": id(),
            }),
        )
        .is_err()
    );
    assert!(staged_rb.is_file());
    request(
        &h.st,
        &PHONE,
        "/attachments/cancel",
        json!({"handle": h_rb}),
    )?;
    assert!(!staged_rb.exists());
    Ok(())
}

fn set_file_modified(path: &Path, modified: std::time::SystemTime) -> Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(modified)?;
    Ok(())
}

#[cfg(windows)]
fn set_dir_modified(path: &Path, modified: std::time::SystemTime) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
    };
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .set_modified(modified)?;
    Ok(())
}

#[cfg(unix)]
fn set_dir_modified(path: &Path, modified: std::time::SystemTime) -> Result<()> {
    fs::File::open(path)?.set_modified(modified)?;
    Ok(())
}

#[test]
fn uploads_sweep_cleans_expired_recalled_files_without_uploaded_files_dir() -> Result<()> {
    use std::time::SystemTime;

    let dir = TempDir::new()?;
    let st = State::open(dir.path())?;
    let uploaded_dir = st.dir.join("uploaded-files");
    let recalled_root = st.dir.join("recalled-files");
    assert!(!uploaded_dir.exists(), "uploaded-files must be absent");

    let expired_time = SystemTime::now() - Duration::from_secs(25 * 3600);
    let recent_time = SystemTime::now() - Duration::from_secs(3600);
    let png = tiny_png_bytes()?;

    // 1. Expired recalled attachment inside a fresh-mtime <uuid> parent dir -> removed by file mtime.
    let expired = crate::uploads::materialize_recalled_file(&st, "old.png", "image/png", &png)?;
    set_file_modified(&expired.file_path, expired_time)?;

    // 2. Fresh recalled attachment -> kept.
    let fresh = crate::uploads::materialize_recalled_file(&st, "fresh.png", "image/png", &png)?;

    // 3. Mixed-age <uuid> dir (old file + recent sibling) -> kept because latest file mtime < 24h.
    let mixed = crate::uploads::materialize_recalled_file(&st, "old.txt", "text/plain", b"old")?;
    let mixed_recent = mixed.parent_dir.join("recent.txt");
    fs::write(&mixed_recent, b"recent")?;
    set_file_modified(&mixed.file_path, expired_time)?;
    set_file_modified(&mixed_recent, recent_time)?;

    // 4. Empty expired and fresh <uuid> subdirs.
    let empty_expired = recalled_root.join("empty-expired");
    fs::create_dir_all(&empty_expired)?;
    set_dir_modified(&empty_expired, expired_time)?;
    assert!(
        fs::metadata(&empty_expired)?.modified()?.elapsed()? >= Duration::from_secs(24 * 3600)
    );
    let empty_fresh = recalled_root.join("empty-fresh");
    fs::create_dir_all(&empty_fresh)?;

    // 5. Stray top-level files directly under recalled-files/.
    let stray_expired = recalled_root.join("stray-expired.tmp");
    fs::write(&stray_expired, b"expired")?;
    set_file_modified(&stray_expired, expired_time)?;
    let stray_fresh = recalled_root.join("stray-fresh.tmp");
    fs::write(&stray_fresh, b"fresh")?;

    assert!(!uploaded_dir.exists());
    st.write_silent(|db| crate::uploads::sweep(db, &st.dir))?;

    assert!(!expired.parent_dir.exists(), "expired recalled dir must be removed");
    assert!(fresh.file_path.is_file(), "fresh recalled file must be preserved");
    assert_eq!(fs::read(&fresh.file_path)?, png);
    assert!(mixed.file_path.is_file(), "mixed-age dir must keep older sibling");
    assert!(mixed_recent.is_file(), "mixed-age dir must keep recent sibling");
    assert!(!empty_expired.exists(), "expired empty dir must be removed");
    assert!(empty_fresh.is_dir(), "fresh empty dir must be preserved");
    assert!(!stray_expired.exists(), "expired stray file must be removed");
    assert!(stray_fresh.is_file(), "fresh stray file must be preserved");

    // Startup sweep via State::open also cleans newly expired recalled directories.
    drop(st);
    set_file_modified(&fresh.file_path, expired_time)?;
    let _reopened = State::open(dir.path())?;
    assert!(
        !fresh.parent_dir.exists(),
        "State::open startup sweep must remove expired recalled dir"
    );
    Ok(())
}
