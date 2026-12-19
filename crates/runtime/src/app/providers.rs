//! Owner actions that may use a provider credential. Never return a key or its
//! reference, including on malformed input or a failed discovery request.
use super::{Desktop, cleanup_credentials};
use crate::{
    credentials::{ApiKey, provider_scope},
    discovery,
};
use serde::Deserialize;
use thousandponds_core::{Protocol, Provider, RuntimeProvider};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProviderForm {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    id: Option<String>,
    name: String,
    protocol: Protocol,
    url: String,
    api_key: String,
    models: Vec<String>,
    custom_models: Vec<String>,
    default_model: String,
    is_default: bool,
}

impl Desktop {
    fn provider(&self, id: Option<&str>) -> Result<Option<RuntimeProvider>, String> {
        id.map(|id| self.store.runtime_provider(id).map_err(|e| e.to_string()))
            .transpose()
    }

    fn provider_key(
        &self,
        current: Option<&RuntimeProvider>,
        protocol: Protocol,
        endpoint: &str,
        supplied: String,
    ) -> Result<ApiKey, String> {
        if !supplied.is_empty() {
            return ApiKey::new(supplied);
        }
        let old = current.ok_or("请填写供应商的 API Key")?;
        if old.provider.protocol != protocol || old.provider.url != endpoint {
            return Err("更改协议或地址后请重新填写 API Key".into());
        }
        self.vault.read(
            &old.credential_ref,
            endpoint,
            &provider_scope(&old.provider),
        )
    }

    pub(super) fn fetch_models(
        &self,
        id: Option<&str>,
        protocol: Protocol,
        url: &str,
        api_key: String,
    ) -> Result<Vec<String>, String> {
        let (endpoint, _) = discovery::endpoints(protocol, url)?;
        let current = self.provider(id)?;
        let key = self.provider_key(current.as_ref(), protocol, &endpoint, api_key)?;
        discovery::fetch(protocol, url, &key)
    }

    pub(super) fn save_provider(&self, form: ProviderForm) -> Result<String, String> {
        let (url, _) = discovery::endpoints(form.protocol, &form.url)?;
        let current = self.provider(form.id.as_deref())?;
        let replace = !form.api_key.is_empty();
        let key = self.provider_key(current.as_ref(), form.protocol, &url, form.api_key)?;
        let p = Provider {
            id: form.id.unwrap_or_else(|| Uuid::new_v4().to_string()),
            name: form.name.trim().to_owned(),
            protocol: form.protocol,
            url,
            models: form.models,
            custom_models: form.custom_models,
            default_model: form.default_model,
            is_default: form.is_default,
        };
        if form.url.contains(key.expose()) {
            return Err("供应商名称、地址和模型 ID 不能包含凭证".into());
        }
        self.persist_provider(p, key, current, replace)
    }

    pub(super) fn persist_provider(
        &self,
        p: Provider,
        key: ApiKey,
        current: Option<RuntimeProvider>,
        replace: bool,
    ) -> Result<String, String> {
        p.validate().map_err(|e| e.to_string())?;
        if [&p.url, &p.name]
            .into_iter()
            .chain(&p.models)
            .chain(&p.custom_models)
            .any(|field| field.contains(key.expose()))
        {
            return Err("供应商名称、地址和模型 ID 不能包含凭证".into());
        }
        let expected = current.as_ref().map(|v| v.credential_ref.as_str());
        let scope = provider_scope(&p);
        if let Some(old) = &current
            && !replace
            && scope == provider_scope(&old.provider)
        {
            self.store
                .save_provider(&p, &old.credential_ref, expected, false)
                .map_err(|e| e.to_string())?;
        } else {
            // Only the owner can approve a new set of models. A refreshed
            // catalog is re-sealed even when the secret itself did not change.
            let reference =
                self.vault
                    .save(&p.url, &scope, ApiKey::new(key.expose().to_owned())?)?;
            self.store
                .save_provider(&p, &reference, expected, replace)
                .map_err(|e| {
                    if self.vault.delete(&reference).is_err() {
                        return "供应商未保存，清理新凭证失败，请检查系统凭证库。".to_owned();
                    }
                    e.to_string()
                })?;
            cleanup_credentials(&self.store, self.vault.as_ref());
        }
        Ok(p.id)
    }
}
