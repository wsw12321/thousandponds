-- 在已有记忆上启用索引，调用者以事务包围整个迁移。
CREATE VIRTUAL TABLE tri USING fts5(
  body, content='recallable', content_rowid='id', tokenize='trigram'
);
INSERT INTO tri(tri,rank) VALUES('secure-delete',1);
CREATE TRIGGER memory_insert AFTER INSERT ON memories BEGIN
  INSERT INTO tri(rowid,body) SELECT id,body FROM recallable WHERE id=new.id;
END;
CREATE TRIGGER memory_delete AFTER DELETE ON memories
WHEN old.state='retained' AND old.confirmed_at IS NOT NULL BEGIN
  INSERT INTO tri(tri,rowid,body) VALUES('delete',old.id,old.body);
END;
CREATE TRIGGER memory_update AFTER UPDATE ON memories BEGIN
  INSERT INTO tri(tri,rowid,body)
    SELECT 'delete',old.id,old.body WHERE old.state='retained' AND old.confirmed_at IS NOT NULL;
  INSERT INTO tri(rowid,body) SELECT id,body FROM recallable WHERE id=new.id;
END;
INSERT INTO tri(tri) VALUES('rebuild');
INSERT INTO tri(tri,rank) VALUES('integrity-check',1);
