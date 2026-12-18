use crate::{
    db::{assistant, list, service},
    *,
};
use rusqlite::params;
use url::Url;

pub(crate) fn create(
    db: &Connection,
    parent: Option<&str>,
    name: &str,
    deletable: bool,
    by_assistant: bool,
) -> Result<Assistant> {
    let name = name.trim();
    require(
        bounded(name, 80) && !name.chars().any(char::is_control),
        "助手名称需为 1 至 80 个可见字符",
    )?;
    let id = id();
    let (root, depth, service_id) = if let Some(parent) = parent {
        let upper = assistant(db, parent)?;
        let depth: i64 = db.query_row(
            "SELECT depth+1 FROM assistants WHERE id=?1",
            [parent],
            |r| r.get(0),
        )?;
        require(depth <= 8, "助手层级不能超过 8 层")?;
        (
            upper.root_id,
            depth,
            upper.service_id.filter(|_| by_assistant),
        )
    } else {
        (id.clone(), 1, None)
    };
    let creator = parent.filter(|_| by_assistant);
    db.execute(
        "INSERT INTO assistants(id,root_id,parent_id,creator_id,name,deletable,service_id,depth,created_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![id, root, parent, creator, name, by_assistant || deletable, service_id, depth, now()],
    )?;
    assistant(db, &id)
}

/// Resolve only strictly lower assistants sharing this exact authorization.
/// A guessed ID outside that scope gets the same answer as an unknown ID.
pub(crate) fn subordinate(db: &Connection, actor: &Task, target: &str) -> Result<Assistant> {
    let allowed: bool = db.query_row(
        "WITH RECURSIVE below(id) AS (
            SELECT id FROM assistants WHERE parent_id=?1 AND deleted_at IS NULL
            UNION ALL SELECT a.id FROM assistants a JOIN below b ON a.parent_id=b.id WHERE a.deleted_at IS NULL)
        SELECT EXISTS(SELECT 1 FROM below JOIN assistants USING(id)
            WHERE id=?2 AND root_id=?3 AND service_id=?4)",
        params![actor.assistant_id, target, actor.root_id, actor.service_id],
        |r| r.get(0),
    )?;
    require(allowed, "目标不在已授权的下级范围内")?;
    assistant(db, target)
}

pub(crate) fn idle(db: &Connection, id: &str) -> Result<()> {
    let busy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM unfinished WHERE assistant_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    require(!busy, "该助手仍有未结束任务，请先完成或取消")
}

pub(crate) fn archive(db: &Connection, target: &Assistant, by_assistant: bool) -> Result<()> {
    require(
        !by_assistant || target.deletable,
        "该助手受用户保护，不能删除",
    )?;
    let children: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistants WHERE parent_id=?1 AND deleted_at IS NULL)",
        [&target.id],
        |r| r.get(0),
    )?;
    require(!children, "该助手仍有下级，不能删除")?;
    idle(db, &target.id)?;
    db.execute(
        "UPDATE assistants SET deleted_at=?1,service_id=NULL WHERE id=?2",
        params![now(), target.id],
    )?;
    Ok(())
}

pub(crate) fn valid_endpoint(value: &str) -> bool {
    value.len() <= 2048
        && value.starts_with("https://")
        && !value.starts_with("https:///")
        && !value.contains(['@', '\\'])
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        && Url::parse(value).is_ok_and(|u| {
            u.has_host()
                && u.as_str().len() <= 2048
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}

impl Store {
    pub fn create_assistant(
        &self,
        parent_id: Option<&str>,
        name: &str,
        deletable: bool,
    ) -> Result<Assistant> {
        self.create_with_provider(parent_id, name, deletable, None, None, false)
    }

    pub fn set_deletable(&self, id: &str, deletable: bool) -> Result<()> {
        self.write(|db| {
            require(
                assistant(db, id)?.creator_id.is_none(),
                "助手创建的支流始终可删除",
            )?;
            db.execute(
                "UPDATE assistants SET deletable=?1 WHERE id=?2",
                params![deletable, id],
            )?;
            Ok(())
        })
    }

    pub fn delete_assistant(&self, id: &str) -> Result<()> {
        self.write(|db| archive(db, &assistant(db, id)?, false))
    }

    pub fn configure(
        &self,
        assistant_id: &str,
        url: &str,
        model: &str,
        credential_ref: &str,
        allow_delegation: bool,
    ) -> Result<Service> {
        require(
            valid_endpoint(url),
            "请输入完整 HTTPS 端点，不能包含凭证、查询或片段",
        )?;
        require(
            bounded(model, 128) && !model.chars().any(|c| c.is_whitespace() || c.is_control()),
            "模型名称格式无效",
        )?;
        require(
            Uuid::parse_str(credential_ref).is_ok_and(|u| {
                u.get_variant() == uuid::Variant::RFC4122
                    && u.get_version_num() == 4
                    && u.to_string() == credential_ref
            }),
            "凭证引用无效",
        )?;
        self.write(|db| {
            let owner = assistant(db, assistant_id)?;
            idle(db, assistant_id)?;
            let sid = id();
            db.execute(
                "INSERT INTO services(id,root_id,url,model,credential_ref,allow_delegation,created_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![sid, owner.root_id, url, model, credential_ref, allow_delegation, now()],
            )?;
            db.execute("UPDATE assistants SET service_id=?1 WHERE id=?2", [&sid, assistant_id])?;
            Ok(service(db, &sid)?.service)
        })
    }

    pub fn bind_service(&self, assistant_id: &str, service_id: Option<&str>) -> Result<()> {
        self.write(|db| {
            let owner = assistant(db, assistant_id)?;
            idle(db, assistant_id)?;
            if let Some(sid) = service_id {
                require(
                    service(db, sid)?.service.root_id == owner.root_id,
                    "服务仅可在同一水系内共用",
                )?;
            }
            db.execute(
                "UPDATE assistants SET service_id=?1 WHERE id=?2",
                params![service_id, assistant_id],
            )?;
            Ok(())
        })
    }

    pub fn runtime_service(&self, service_id: &str) -> Result<RuntimeService> {
        service(&self.connect()?, service_id)
    }

    // An unbound version cannot become active again. Keychain removal is safe
    // outside the transaction, and a failed removal remains visible on restart.
    pub fn unbound_credentials(&self) -> Result<Vec<String>> {
        let db = self.connect()?;
        let mut keys = list(
            &db,
            "SELECT credential_ref FROM services WHERE credential_ref IS NOT NULL
            AND id NOT IN (SELECT id FROM bound_services) ORDER BY rowid",
            [],
            |r| r.get(0),
        )?;
        keys.extend(list(
            &db,
            "SELECT credential_ref FROM retired_provider_keys",
            [],
            |r| r.get::<_, String>(0),
        )?);
        Ok(keys)
    }

    pub fn forget_credential(&self, credential_ref: &str) -> Result<()> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE services SET credential_ref=NULL WHERE credential_ref=?1
                AND id NOT IN (SELECT id FROM bound_services)",
                [credential_ref],
            )?;
            let removed = db.execute(
                "DELETE FROM retired_provider_keys WHERE credential_ref=?1",
                [credential_ref],
            )?;
            require(changed + removed == 1, "凭证引用仍在使用或已移除")
        })
    }
}
