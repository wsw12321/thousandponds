-- 本地实验。模拟两个水系、三个助手，各自的会话和任务由同一作用域约束。
CREATE TABLE assistants (
  id INTEGER PRIMARY KEY,
  root INTEGER NOT NULL,
  UNIQUE(root, id)
) STRICT;
INSERT INTO assistants VALUES (1, 1), (2, 1), (3, 3);

CREATE TABLE turns (
  root INTEGER NOT NULL,
  assistant INTEGER NOT NULL,
  session INTEGER NOT NULL,
  task INTEGER NOT NULL,
  message TEXT NOT NULL,
  PRIMARY KEY(root, assistant, session, task),
  FOREIGN KEY(root, assistant) REFERENCES assistants(root, id)
) STRICT;
INSERT INTO turns VALUES (1,1,10,100,'原始会话中提到茉莉花茶'),
                         (1,1,11,101,'另一次对话'),
                         (1,2,20,200,'支流对话'),
                         (3,3,30,300,'第二个水系的对话');

CREATE TABLE memories (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  root INTEGER NOT NULL,
  assistant INTEGER NOT NULL,
  session INTEGER,
  task INTEGER,
  origin TEXT NOT NULL CHECK (origin IN ('user','assistant')),
  body TEXT NOT NULL CHECK (length(trim(body)) BETWEEN 1 AND 2000),
  state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','retained','retired')),
  confirmed_at INTEGER,
  CHECK ((origin='user' AND session IS NULL AND task IS NULL)
      OR (origin='assistant' AND session IS NOT NULL AND task IS NOT NULL)),
  CHECK (state!='retained' OR confirmed_at IS NOT NULL),
  FOREIGN KEY(root,assistant) REFERENCES assistants(root,id),
  FOREIGN KEY(root,assistant,session,task) REFERENCES turns(root,assistant,session,task)
) STRICT;
CREATE INDEX by_owner ON memories(root,assistant,state,id);
-- 使查询和从头重建索引都只看已确认的有效条目。
CREATE VIEW recallable AS
  SELECT id,root,assistant,body FROM memories
   WHERE state='retained' AND confirmed_at IS NOT NULL;
-- 修改内容要重新确认，旧界面的确认不能套用到更新后的记录。
CREATE TRIGGER require_reconfirmation BEFORE UPDATE OF body ON memories
WHEN old.body!=new.body AND (new.state!='pending' OR new.confirmed_at IS NOT NULL)
BEGIN
  SELECT raise(ABORT, 'reconfirm changed text');
END;
