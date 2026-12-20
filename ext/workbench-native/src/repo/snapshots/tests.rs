use super::*;

#[test]
fn snapshot_cursors_respect_root_visibility_and_gaps() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        db.execute_batch(
            r#"INSERT INTO projects VALUES('root'),('other');
                   INSERT INTO sessions(id,root,goal,branch,base) VALUES
                       ('s','root','','main','base'),('o','other','','main','base');
                   INSERT INTO messages(id,requirement,role,content) VALUES
                       (3,'s','user','a'),(6,'o','user','b');
                   INSERT INTO timeline(id,requirement,at,event) VALUES
                       (3,'s',0,'{"kind":"stage"}'),(4,'s',0,'{"kind":"usage"}'),
                       (5,'s',0,'{"kind":"acp"}'),(6,'o',0,'{"kind":"stage"}');"#,
        )?;
        assert!(snapshot_cursors_valid(db, "root", true, 2, 2)?);
        assert!(snapshot_cursors_valid(db, "root", true, 3, 3)?);
        assert!(!snapshot_cursors_valid(db, "root", true, 4, 3)?);
        assert!(snapshot_cursors_valid(db, "root", false, 4, 3)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 5, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, 4)?);
        assert!(!snapshot_cursors_valid(db, "root", false, -1, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, -1)?);
        Ok(())
    })
}
