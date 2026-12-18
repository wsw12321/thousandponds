//! Owner-only provider registry. An assistant pins the selection made at creation.
//! A change of defaults never silently reroutes existing conversations.
use crate::{
    assistants::{create, idle, valid_endpoint},
    db::{assistant, list},
    *,
};
use rusqlite::{OptionalExtension, Row, params};
use std::collections::HashSet;

impl Provider {
    pub(crate) fn read(r: &Row<'_>) -> rusqlite::Result<Self> {
        let models = |column: &str| {
            serde_json::from_str(&r.get::<_, String>(column)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    r.as_ref().column_index(column).unwrap_or(0),
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        };
        Ok(Self {
            id: r.get("id")?,
            name: r.get("name")?,
            protocol: r.get("protocol")?,
            url: r.get("url")?,
            models: models("models")?,
            custom_models: models("custom_models")?,
            default_model: r.get("default_model")?,
            is_default: r.get("is_default")?,
        })
    }

    pub fn validate(&self) -> Result<()> {
        require(
            bounded(&self.name, 80) && !self.name.chars().any(char::is_control),
            "供应商名称需为 1 至 80 个可见字符",
        )?;
        require(valid_endpoint(&self.url), "请输入有效的 HTTPS 地址")?;
        require(
            self.models.len() <= 2048 && self.custom_models.len() <= 2048,
            "获取和自定义的模型分别最多 2048 个",
        )?;
        let mut seen = HashSet::new();
        for model in self.models.iter().chain(&self.custom_models) {
            require(
                bounded(model, 128) && !model.chars().any(|c| c.is_control() || c.is_whitespace()),
                "模型 ID 需为 1 至 128 个字符，不能含空格或控制符",
            )?;
            require(seen.insert(model), "模型 ID 不能重复")?;
        }
        require(
            self.has_model(&self.default_model),
            "请从该供应商的模型中选择默认模型",
        )
    }
}

fn provider(db: &Connection, id: &str) -> Result<RuntimeProvider> {
    db.query_row("SELECT * FROM providers WHERE id=?1", [id], |row| {
        Ok(RuntimeProvider {
            provider: Provider::read(row)?,
            credential_ref: row.get("credential_ref")?,
        })
    })
    .optional()?
    .ok_or(Error::Invalid("供应商不存在，请刷新后重试"))
}

fn create_service(
    db: &Connection,
    root_id: &str,
    p: &Provider,
    model: &str,
    allow: bool,
) -> Result<String> {
    let sid = id();
    db.execute(
        "INSERT INTO services(id,root_id,url,model,allow_delegation,created_at)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![sid, root_id, p.url, model, allow, now()],
    )?;
    db.execute(
        "INSERT INTO provider_services(service_id,provider_id) VALUES(?1,?2)",
        params![sid, p.id],
    )?;
    Ok(sid)
}

fn bind(db: &Connection, owner: &Assistant, p: &Provider, model: &str, allow: bool) -> Result<()> {
    require(p.has_model(model), "所选模型不在该供应商的模型列表中")?;
    // Reuse only a currently bound grant within the same hierarchy.
    let sid: Option<String> = db
        .query_row(
            "SELECT id FROM active_services
         WHERE root_id=?1 AND provider_id=?2 AND model=?3 AND allow_delegation=?4 LIMIT 1",
            params![owner.root_id, p.id, model, allow],
            |r| r.get(0),
        )
        .optional()?;
    let sid = match sid {
        Some(sid) => sid,
        None => create_service(db, &owner.root_id, p, model, allow)?,
    };
    db.execute(
        "UPDATE assistants SET service_id=?1 WHERE id=?2",
        params![sid, owner.id],
    )?;
    Ok(())
}

fn retire(db: &Connection, reference: &str) -> Result<()> {
    db.execute("INSERT INTO retired_provider_keys VALUES(?1)", [reference])?;
    Ok(())
}

fn make_default(db: &Connection, id: &str) -> Result<()> {
    db.execute("UPDATE providers SET is_default=0 WHERE is_default=1", [])?;
    let changed = db.execute("UPDATE providers SET is_default=1 WHERE id=?1", [id])?;
    require(changed == 1, "供应商不存在，请刷新后重试")
}

impl Store {
    pub fn runtime_provider(&self, id: &str) -> Result<RuntimeProvider> {
        provider(&self.connect()?, id)
    }

    /// The credential is written to the vault first. Verify the previous reference
    /// inside the transaction before replacing it, so a concurrent rotation wins.
    pub fn save_provider(
        &self,
        p: &Provider,
        reference: &str,
        expected: Option<&str>,
        replace_key: bool,
    ) -> Result<()> {
        p.validate()?;
        for value in [&p.id[..], reference] {
            require(
                Uuid::parse_str(value).is_ok_and(|u| {
                    u.get_variant() == uuid::Variant::RFC4122
                        && u.get_version_num() == 4
                        && u.to_string() == value
                }),
                "供应商或凭证引用无效",
            )?;
        }
        self.write(|db| {
            let old = if expected.is_some() {
                Some(provider(db, &p.id)?)
            } else {
                None
            };
            require(
                old.as_ref().map(|v| v.credential_ref.as_str()) == expected,
                "供应商配置已变更，请刷新后重试",
            )?;
            if let Some(old) = &old {
                let services = list(
                    db,
                    "SELECT * FROM active_services WHERE provider_id=?1",
                    [&p.id],
                    Service::read,
                )?;
                require(
                    services.iter().all(|s| p.has_model(&s.model)),
                    "不能移除助手正在使用的模型，请先更换模型或将其添加为自定义模型",
                )?;
                if old.credential_ref != reference {
                    let busy: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM unfinished t JOIN provider_services ps
                         ON t.service_id=ps.service_id WHERE ps.provider_id=?1)",
                        [&p.id],
                        |r| r.get(0),
                    )?;
                    require(!busy, "请先处理该供应商未结束的任务，再更新模型列表或凭证")?;
                    retire(db, &old.credential_ref)?;
                }
                if replace_key || p.url != old.provider.url || p.protocol != old.provider.protocol {
                    require(
                        reference != old.credential_ref,
                        "更新地址或协议时请重新填写 API Key",
                    )?;
                    for service in services {
                        let sid = create_service(
                            db,
                            &service.root_id,
                            p,
                            &service.model,
                            service.allow_delegation,
                        )?;
                        db.execute(
                            "UPDATE assistants SET service_id=?1 WHERE service_id=?2",
                            params![sid, service.id],
                        )?;
                    }
                }
            }
            let values = params![
                p.id,
                p.name,
                p.protocol,
                p.url,
                serde_json::to_string(&p.models)?,
                serde_json::to_string(&p.custom_models)?,
                p.default_model,
                reference
            ];
            if old.is_some() {
                db.execute(
                    "UPDATE providers SET name=?2,protocol=?3,url=?4,models=?5,
                    custom_models=?6,default_model=?7,credential_ref=?8 WHERE id=?1",
                    values,
                )?;
            } else {
                db.execute(
                    "INSERT INTO providers(id,name,protocol,url,models,custom_models,
                    default_model,credential_ref,is_default) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,0)",
                    values,
                )?;
            }
            let has_default: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM providers WHERE is_default=1)",
                [],
                |r| r.get(0),
            )?;
            if p.is_default || !has_default {
                make_default(db, &p.id)?;
            }
            Ok(())
        })
    }

    pub fn set_default_provider(&self, id: &str) -> Result<()> {
        self.write(|db| make_default(db, id))
    }

    pub fn delete_provider(&self, id: &str) -> Result<()> {
        self.write(|db| {
            let old = provider(db, id)?;
            let used: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM active_services WHERE provider_id=?1)", [id], |r| r.get(0))?;
            require(!used, "请先为使用该供应商的助手切换供应商或解除绑定")?;
            retire(db, &old.credential_ref)?;
            db.execute("DELETE FROM providers WHERE id=?1", [id])?;
            if old.provider.is_default {
                db.execute("UPDATE providers SET is_default=1 WHERE rowid=(SELECT min(rowid) FROM providers)", [])?;
            }
            Ok(())
        })
    }

    pub fn create_with_provider(
        &self,
        parent: Option<&str>,
        name: &str,
        deletable: bool,
        provider_id: Option<&str>,
        model: Option<&str>,
        allow_delegation: bool,
    ) -> Result<Assistant> {
        self.write(|db| {
            let p = match provider_id {
                Some(id) => Some(provider(db, id)?.provider),
                None => db
                    .query_row(
                        "SELECT * FROM providers WHERE is_default=1",
                        [],
                        Provider::read,
                    )
                    .optional()?,
            };
            let owner = create(db, parent, name, deletable, false)?;
            if let Some(p) = p {
                bind(
                    db,
                    &owner,
                    &p,
                    model.unwrap_or(&p.default_model),
                    allow_delegation,
                )?;
                assistant(db, &owner.id)
            } else {
                require(model.is_none() && !allow_delegation, "请先添加供应商")?;
                Ok(owner)
            }
        })
    }

    pub fn bind_provider(
        &self,
        assistant_id: &str,
        provider_id: &str,
        model: &str,
        allow: bool,
    ) -> Result<()> {
        self.write(|db| {
            let owner = assistant(db, assistant_id)?;
            idle(db, assistant_id)?;
            bind(
                db,
                &owner,
                &provider(db, provider_id)?.provider,
                model,
                allow,
            )
        })
    }
}
