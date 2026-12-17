//! Disposable experiments only. No service, credentials or user files.
use rusqlite::{Connection, Result, params};
use std::{fs, io::Write, path::Path, process, time::Instant};
use tempfile::tempdir;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    assert_eq!(mode, "wal");
    db.execute_batch(
        "PRAGMA synchronous=FULL;
         PRAGMA foreign_keys=ON;
         PRAGMA secure_delete=ON;
         PRAGMA trusted_schema=OFF;",
    )?;
    for (name, want) in [
        ("synchronous", 2),
        ("foreign_keys", 1),
        ("secure_delete", 1),
        ("trusted_schema", 0),
    ] {
        assert_eq!(
            db.pragma_query_value(None, name, |r| r.get::<_, i64>(0))?,
            want
        );
    }
    Ok(db)
}

fn install(db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(include_str!("index.sql"))?;
    tx.commit()
}

fn fresh(path: &Path) -> Result<Connection> {
    let db = open(path)?;
    db.execute_batch(include_str!("schema.sql"))?;
    install(&db)?;
    Ok(db)
}

fn verify(db: &Connection) -> Result<()> {
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );
    db.execute_batch("INSERT INTO tri(tri,rank) VALUES('integrity-check',1)")
}

fn user_note(db: &Connection, owner: (i64, i64), body: &str) -> Result<i64> {
    db.query_row(
        "INSERT INTO memories(root,assistant,origin,body,state,confirmed_at)
         VALUES (?1,?2,'user',?3,'retained',unixepoch()) RETURNING id",
        params![owner.0, owner.1, body],
        |r| r.get(0),
    )
}

// 由已授权的任务上下文确定 owner。FTS MATCH 还会解析自己的查询语法。
fn phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', "\"\""))
}

const SCAN: &str =
    "SELECT id FROM recallable WHERE root=?1 AND assistant=?2 AND instr(lower(body),lower(?3))>0
     ORDER BY id DESC LIMIT 5";
const INDEXED: &str = "SELECT m.id FROM tri JOIN recallable m ON m.id=tri.rowid
     WHERE m.root=?1 AND m.assistant=?2 AND tri MATCH ?4 AND instr(lower(m.body),lower(?3))>0
     ORDER BY m.id DESC LIMIT 5";

fn recall(db: &Connection, owner: (i64, i64), query: &str, use_index: bool) -> Result<Vec<i64>> {
    let q = query.trim();
    if q.is_empty() || q.contains('\0') || q.chars().count() > 128 {
        return Ok(vec![]);
    }
    let indexed = use_index && q.chars().count() >= 3;
    let mut stmt = db.prepare_cached(if indexed { INDEXED } else { SCAN })?;
    let mut hits = vec![];
    let mut rows = if indexed {
        stmt.query(params![owner.0, owner.1, q, phrase(q)])?
    } else {
        stmt.query(params![owner.0, owner.1, q])?
    };
    while let Some(row) = rows.next()? {
        hits.push(row.get(0)?);
    }
    Ok(hits)
}

fn tri_hits(db: &Connection, q: &str) -> Result<i64> {
    db.query_row(
        "SELECT count(*) FROM tri WHERE tri MATCH ?1",
        [phrase(q)],
        |r| r.get(0),
    )
}

#[test]
fn chinese_recall_and_scope() -> Test {
    let dir = tempdir()?;
    let db = fresh(&dir.path().join("words.db"))?;
    let (version, source_id, fts5): (String, String, bool) = db.query_row(
        "SELECT sqlite_version(),sqlite_source_id(),sqlite_compileoption_used('ENABLE_FTS5')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    println!("SQLite {version} {source_id} ENABLE_FTS5={fts5}");
    assert!(fts5);
    let owner = (1, 1);
    let a = user_note(&db, owner, "早上喜欢喝茉莉花茶，周末在杭州西湖散步")?;
    let b = user_note(&db, owner, "每周整理AI周报；标签为A\"B、50%_甲、📖阅读")?;
    db.execute_batch(
        "CREATE VIRTUAL TABLE words USING fts5(body,tokenize='unicode61');
                      INSERT INTO words(rowid,body) SELECT id,body FROM recallable;",
    )?;
    let mut counts = [0_usize; 4];
    let samples = [
        ("茶", a),
        ("湖", a),
        ("茉莉", a),
        ("花茶", a),
        ("杭州", a),
        ("周报", b),
        ("茉莉花", a),
        ("茉莉花茶", a),
        ("在杭州西湖", a),
        ("杭州西湖散步", a),
        ("AI周报", b),
        ("ai周报", b),
        ("A\"B", b),
        ("50%_甲", b),
        ("📖阅读", b),
    ];
    for (q, id) in samples {
        let words: i64 = db.query_row(
            "SELECT count(*) FROM words WHERE words MATCH ?1",
            [phrase(q)],
            |r| r.get(0),
        )?;
        let tri = tri_hits(&db, q)?;
        let scan = recall(&db, owner, q, false)?;
        let both = recall(&db, owner, q, true)?;
        println!("{q:?}: unicode61={words} trigram={tri} instr={scan:?} hybrid={both:?}");
        assert_eq!(scan, [id]);
        assert_eq!(both, [id]);
        assert_eq!(tri, i64::from(q.chars().count() >= 3));
        for (idx, hit) in [words == 1, tri == 1, !scan.is_empty(), !both.is_empty()]
            .into_iter()
            .enumerate()
        {
            counts[idx] += usize::from(hit);
        }
    }
    println!(
        "positive hits / {} [unicode61,trigram,instr,hybrid] = {counts:?}",
        samples.len()
    );
    assert_eq!(counts, [2, 9, 15, 15]);
    for q in [
        "",
        " ",
        "\0",
        "茶\" OR \"周报",
        "%_",
        "?",
        "西子湖",
        "晨间饮品",
        "我喜欢什么茶？",
        "週報",
    ] {
        let expected = if q == "%_" { vec![b] } else { vec![] };
        for indexed in [false, true] {
            assert_eq!(recall(&db, owner, q, indexed)?, expected);
        }
    }
    // 多个更近的同文条目，确保先过滤、再排序截断。
    for _ in 0..7 {
        user_note(&db, (1, 2), "茉莉花茶")?;
        user_note(&db, (3, 3), "茉莉花茶")?;
    }
    for q in ["花茶", "茉莉花茶"] {
        assert_eq!(recall(&db, owner, q, true)?, [a]);
        assert_eq!(recall(&db, (3, 3), q, true)?.len(), 5);
        assert!(recall(&db, (3, 1), q, true)?.is_empty());
    }
    verify(&db)?;
    Ok(())
}

// 助手提议只能带来源与正文。模拟由用户界面确认当前看到的原文及范围。
fn suggest(db: &Connection, owner: (i64, i64), source: (i64, i64), text: &str) -> Result<i64> {
    db.query_row(
        "INSERT INTO memories(root,assistant,session,task,origin,body)
         VALUES(?1,?2,?3,?4,'assistant',?5) RETURNING id",
        params![owner.0, owner.1, source.0, source.1, text],
        |r| r.get(0),
    )
}

fn confirm(db: &Connection, owner: (i64, i64), id: i64, seen: &str) -> Result<usize> {
    db.execute(
        "UPDATE memories SET state='retained', confirmed_at=unixepoch()
         WHERE root=?1 AND assistant=?2 AND id=?3 AND body=?4 AND state!='retained'",
        params![owner.0, owner.1, id, seen],
    )
}

#[test]
fn confirmation_retirement_and_rebuild() -> Test {
    let dir = tempdir()?;
    let file = dir.path().join("review.db");
    let db = open(&file)?;
    db.execute_batch(include_str!("schema.sql"))?;
    let owner = (1, 1);
    let old = "旅行先查高铁票";
    let revised = "旅行先查火车票";
    let marker = user_note(&db, owner, "常用日历为纸质日历")?;
    let id = suggest(&db, owner, (10, 100), old)?;
    install(&db)?; // 已有数据上迁移
    assert_eq!(recall(&db, owner, "纸质日历", true)?, [marker]);
    assert!(suggest(&db, owner, (20, 200), "其他助手").is_err());
    assert!(suggest(&db, owner, (30, 300), "其他水系").is_err());
    assert!(suggest(&db, owner, (10, 101), "会话任务错配").is_err());
    assert!(
        db.execute("UPDATE memories SET state='retained' WHERE id=?1", [id])
            .is_err()
    );
    assert_eq!(confirm(&db, (1, 2), id, old)?, 0);
    assert_eq!(tri_hits(&db, old)?, 0);
    assert!(recall(&db, owner, "票", false)?.is_empty());
    assert_eq!(confirm(&db, owner, id, old)?, 1);
    assert_eq!(tri_hits(&db, old)?, 1);
    assert!(
        db.execute(
            "UPDATE memories SET body=?1 WHERE id=?2",
            params![revised, id]
        )
        .is_err()
    );
    db.execute(
        "UPDATE memories SET body=?1, state='pending',confirmed_at=NULL WHERE id=?2",
        params![revised, id],
    )?;
    assert_eq!(confirm(&db, owner, id, old)?, 0);
    assert_eq!(tri_hits(&db, old)?, 0);
    assert_eq!(tri_hits(&db, revised)?, 0);
    assert_eq!(confirm(&db, owner, id, revised)?, 1);
    assert_eq!(tri_hits(&db, revised)?, 1);
    let later = db.query_row(
        "SELECT root,assistant FROM turns WHERE session=11 AND task=101",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(recall(&db, later, "火车票", true)?, [id]);
    assert!(recall(&db, later, "茉莉花茶", true)?.is_empty()); // 仅存在于对话
    db.execute("UPDATE memories SET state='retired' WHERE id=?1", [id])?;
    assert_eq!(tri_hits(&db, revised)?, 0);
    // 模拟旧索引同步遗漏。仅凭索引会误命中，回查主表仍能阻止弃用条目泄漏。
    db.execute(
        "INSERT INTO tri(rowid,body) VALUES (?1,?2)",
        params![id, revised],
    )?;
    assert_eq!(tri_hits(&db, revised)?, 1);
    assert!(recall(&db, owner, revised, true)?.is_empty());
    assert!(
        db.execute_batch("INSERT INTO tri(tri,rank) VALUES('integrity-check',1)")
            .is_err()
    );
    db.execute_batch("INSERT INTO tri(tri) VALUES('rebuild')")?;
    assert_eq!(tri_hits(&db, revised)?, 0);
    assert!(recall(&db, owner, "票", true)?.is_empty());
    assert_eq!(confirm(&db, owner, id, revised)?, 1);
    verify(&db)?;
    drop(db);
    let mut db = open(&file)?;
    assert_eq!(recall(&db, owner, "火车票", true)?, [id]);
    let tx = db.transaction()?;
    tx.execute("DELETE FROM memories WHERE id=?1", [id])?;
    assert_eq!(tri_hits(&tx, revised)?, 0);
    tx.rollback()?;
    assert_eq!(tri_hits(&db, revised)?, 1);
    db.execute("DELETE FROM memories WHERE id=?1", [id])?;
    assert_eq!(tri_hits(&db, revised)?, 0);
    drop(db);
    let db = open(&file)?;
    assert_eq!(tri_hits(&db, revised)?, 0);
    assert!(recall(&db, owner, "票", true)?.is_empty());
    assert_eq!(recall(&db, owner, "日历", true)?, [marker]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM turns WHERE task=100", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    verify(&db)?;
    Ok(())
}

#[test]
fn old_readers_and_backups_are_separate() -> Test {
    let dir = tempdir()?;
    let file = dir.path().join("snapshots.db");
    let before = dir.path().join("before.db");
    let after = dir.path().join("after.db");
    let db = fresh(&file)?;
    let owner = (1, 1);
    let q = "茉莉花茶";
    let id = suggest(&db, owner, (10, 100), q)?;
    assert_eq!(confirm(&db, owner, id, q)?, 1);
    db.backup(
        rusqlite::MAIN_DB,
        &before,
        None::<fn(rusqlite::backup::Progress)>,
    )?;
    let reader = open(&file)?;
    reader.execute_batch("BEGIN")?;
    assert_eq!(recall(&reader, owner, q, true)?, [id]);
    db.execute("DELETE FROM memories WHERE id=?1", [id])?;
    assert_eq!(tri_hits(&db, q)?, 0);
    assert_eq!(recall(&reader, owner, q, true)?, [id]);
    reader.execute_batch("COMMIT")?;
    assert!(recall(&reader, owner, q, true)?.is_empty());
    db.backup(
        rusqlite::MAIN_DB,
        &after,
        None::<fn(rusqlite::backup::Progress)>,
    )?;
    let old = open(&before)?;
    let new = open(&after)?;
    assert_eq!(tri_hits(&old, q)?, 1);
    assert_eq!(tri_hits(&new, q)?, 0);
    assert!(db.query_row(
        "SELECT instr(message,?1)>0 FROM turns WHERE task=100",
        [q],
        |r| r.get::<_, bool>(0)
    )?);
    for conn in [&db, &old, &new] {
        verify(conn)?;
    }
    Ok(())
}

const OLD: &str = "原始行程代号青虹云";
const NEW: &str = "修订行程代号白羽兰";

// 独立子进程模拟退出，不让 Connection::drop 完成最后一次 checkpoint。
fn abruptly_exit(commit: bool) -> Test {
    let path = Path::new("lab.db");
    fs::File::create_new(path)?;
    let mut db = fresh(path)?;
    db.execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE);")?;
    let id = user_note(&db, (1, 1), OLD)?;
    let checkpoint = fs::metadata("lab.db-wal")?.len();
    fs::File::create_new("prefix")?.write_all(checkpoint.to_string().as_bytes())?;
    let tx = db.transaction()?;
    tx.execute("DELETE FROM memories WHERE id=?1", [id])?;
    user_note(&tx, (1, 1), NEW)?;
    if commit {
        tx.commit()?;
    } else {
        tx.cache_flush()?;
    }
    assert!(fs::metadata("lab.db-wal")?.len() > checkpoint);
    process::exit(42)
}

#[test]
fn recovery_after_exit_and_partial_wal() -> Test {
    const MODE: &str = "THOUSANDPONDS_SQLITE_CHILD";
    if let Ok(mode) = std::env::var(MODE) {
        return abruptly_exit(mode == "commit");
    }
    for mode in ["pending", "commit"] {
        let dir = tempdir()?;
        let status = process::Command::new(std::env::current_exe()?)
            .args(["--exact", "recovery_after_exit_and_partial_wal"])
            .current_dir(dir.path())
            .env(MODE, mode)
            .status()?;
        assert_eq!(status.code(), Some(42));
        let file = dir.path().join("lab.db");
        let bytes = fs::read(dir.path().join("lab.db-wal"))?;
        // 独立模拟新事务的尾部未完整落盘。仅写临时副本，不改原库。
        if mode == "commit" {
            let prefix: usize = fs::read_to_string(dir.path().join("prefix"))?.parse()?;
            assert!(bytes.windows(OLD.len()).any(|w| w == OLD.as_bytes()));
            for end in [prefix, (prefix + bytes.len()) / 2, bytes.len() - 1] {
                let snapshot = tempdir()?;
                let copy = snapshot.path().join("copy.db");
                fs::copy(&file, &copy)?;
                fs::write(snapshot.path().join("copy.db-wal"), &bytes[..end])?;
                let db = open(&copy)?;
                verify(&db)?;
                assert_eq!((tri_hits(&db, OLD)?, tri_hits(&db, NEW)?), (1, 0));
                println!(
                    "WAL {end}/{} bytes: previous transaction intact",
                    bytes.len()
                );
            }
        }
        let db = open(&file)?;
        verify(&db)?;
        let expect = if mode == "commit" { (0, 1) } else { (1, 0) };
        assert_eq!((tri_hits(&db, OLD)?, tri_hits(&db, NEW)?), expect);
    }
    Ok(())
}

fn measure(db: &Connection, q: &str, indexed: bool) -> Result<(u128, u128)> {
    let mut us = Vec::new();
    let expected = recall(db, (1, 1), q, false)?;
    for _ in 0..51 {
        let start = Instant::now();
        let got = recall(db, (1, 1), q, indexed)?;
        us.push(start.elapsed().as_micros());
        assert_eq!(got, expected);
    }
    us.sort_unstable();
    Ok((us[25], us[48]))
}

#[test]
fn compare_costs() -> Test {
    for n in [1000, 10000] {
        let dir = tempdir()?;
        let db = open(&dir.path().join("cost.db"))?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute(
            "WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<?1)
             INSERT INTO memories(root,assistant,origin,body,state,confirmed_at)
             SELECT 1,1,'user',printf('周报资料编号%06d，请在星期五归档%s',i,
                  CASE WHEN i=1 THEN '蓝莓蛋糕' ELSE '项目会议' END),'retained',unixepoch() FROM nums",
             [n])?;
        let size = || {
            db.query_row(
                "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        let before = size()?;
        let start = Instant::now();
        install(&db)?;
        let build = start.elapsed();
        println!(
            "n={n} logical bytes {before} -> {}, migration {build:?}",
            size()?
        );
        for q in ["蛋糕", "蓝莓蛋糕", "星期五", "未出现的词"] {
            println!(
                "{q}: hot p50/p95 µs, instr {:?}, hybrid {:?}",
                measure(&db, q, false)?,
                measure(&db, q, true)?
            );
        }
        verify(&db)?;
    }
    Ok(())
}
