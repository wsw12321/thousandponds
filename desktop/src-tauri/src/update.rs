//! The renderer may select a channel and authorize a displayed version. It has
//! no updater capability and never supplies keys, URLs, arguments or paths.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Manager, Runtime};
use thousandponds_runtime::app::Desktop;

#[cfg(any(windows, target_os = "linux"))]
use super::{
    update_manifest as manifest, update_platform as platform, update_transport as transport,
};

const RELEASES: &str = "https://github.com/wsw12321/thousandponds/releases";
const BUSY: &str = "已有更新操作正在进行，请稍候。";
const INVALID: &str = "更新选择已失效，请重新检查并确认要安装的版本。";
const UNAVAILABLE: &str = "当前安装暂不支持在线更新，请打开发布页。";

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Channel {
    Stable,
    Preview,
}
impl Channel {
    fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Preview => "preview",
        }
    }
}

// Struct variants reject extra fields, including on parameterless commands.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    UpdateStatus {},
    SetUpdateChannel {
        channel: Channel,
    },
    CheckUpdate {},
    InstallUpdate {
        version: String,
        channel: Channel,
        authorized: bool,
    },
    OpenReleases {},
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Availability {
    #[cfg(not(any(windows, target_os = "linux")))]
    Unsupported,
    #[cfg(any(windows, target_os = "linux"))]
    Unconfigured,
    #[cfg(windows)]
    NotInstalled,
    #[cfg(target_os = "linux")]
    LinuxManual,
    #[cfg(target_os = "linux")]
    AppimageUnavailable,
    Ready,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Idle,
    Checking,
    Available,
    #[cfg(any(windows, target_os = "linux", test))]
    Current,
    #[cfg(any(windows, target_os = "linux", test))]
    Ahead,
    Downloading,
    Installing,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    current_version: String,
    channel: Channel,
    availability: Availability,
    phase: Phase,
    candidate: Option<Offer>,
    downloaded: u64,
    message: Option<String>,
    #[serde(skip)]
    closing: bool,
    #[cfg(target_os = "linux")]
    #[serde(skip)]
    image: Option<std::sync::Arc<platform::Installation>>,
}

#[derive(Serialize)]
struct Offer {
    version: String,
    notes: String,
    size: u64,
    #[cfg(any(windows, target_os = "linux"))]
    #[serde(skip)]
    signed: std::sync::Arc<manifest::Manifest>,
}

#[cfg(any(windows, target_os = "linux"))]
fn keys() -> Result<(&'static str, &'static str), String> {
    #[cfg(not(feature = "updater-fixture"))]
    let keys = (
        option_env!("THOUSANDPONDS_STABLE_PUBKEY"),
        option_env!("THOUSANDPONDS_PREVIEW_PUBKEY"),
    );
    #[cfg(feature = "updater-fixture")]
    let keys = (
        option_env!("THOUSANDPONDS_FIXTURE_STABLE_PUBKEY"),
        option_env!("THOUSANDPONDS_FIXTURE_PREVIEW_PUBKEY"),
    );
    let (stable, preview) = (
        keys.0.ok_or(UNAVAILABLE)?.trim(),
        keys.1.ok_or(UNAVAILABLE)?.trim(),
    );
    manifest::validate_keys(stable, preview)?;
    Ok((stable, preview))
}

#[cfg(any(windows, target_os = "linux"))]
fn key(channel: Channel) -> Result<&'static str, String> {
    let (stable, preview) = keys()?;
    Ok(match channel {
        Channel::Stable => stable,
        Channel::Preview => preview,
    })
}

#[cfg(not(target_os = "linux"))]
fn availability(_version: &str) -> Availability {
    #[cfg(windows)]
    {
        if keys().is_err() {
            Availability::Unconfigured
        } else if !cfg!(target_arch = "x86_64") || platform::installed(_version).is_err() {
            Availability::NotInstalled
        } else {
            Availability::Ready
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Availability::Unsupported
}

#[cfg(any(windows, target_os = "linux", test))]
fn compare(current: &str, offered: &str) -> Result<Phase, String> {
    use semver::Version;
    use std::cmp::Ordering;
    let current = Version::parse(current).map_err(|_| INVALID)?;
    let offered = Version::parse(offered).map_err(|_| INVALID)?;
    Ok(match current.cmp_precedence(&offered) {
        Ordering::Less => Phase::Available,
        Ordering::Equal => Phase::Current,
        Ordering::Greater => Phase::Ahead,
    })
}

impl Status {
    fn ensure_idle(&self) -> Result<(), String> {
        if self.closing
            || matches!(
                self.phase,
                Phase::Checking | Phase::Downloading | Phase::Installing
            )
        {
            return Err(BUSY.into());
        }
        Ok(())
    }

    fn reset(&mut self, phase: Phase) {
        self.phase = phase;
        self.candidate = None;
        self.message = None;
        self.downloaded = 0;
    }

    fn start_download(
        &mut self,
        channel: Channel,
        version: &str,
        approved: bool,
    ) -> Result<(), String> {
        self.ensure_idle()?;
        if self.availability != Availability::Ready
            || !approved
            || self.channel != channel
            || self.phase != Phase::Available
            || self
                .candidate
                .as_ref()
                .is_none_or(|offer| offer.version != version)
        {
            return Err(INVALID.into());
        }
        self.phase = Phase::Downloading;
        Ok(())
    }
}

pub(super) struct Controller(Mutex<Status>);

impl Controller {
    pub(super) fn new(host: &Desktop, current_version: String) -> Result<Self, String> {
        let channel = match host.update_channel()?.as_str() {
            "stable" => Channel::Stable,
            "preview" => Channel::Preview,
            _ => return Err(INVALID.into()),
        };
        #[cfg(target_os = "linux")]
        let (availability, image) = if !platform::is_appimage() {
            (Availability::LinuxManual, None)
        } else if keys().is_err() {
            (Availability::Unconfigured, None)
        } else {
            match platform::Installation::detect(&current_version) {
                Ok(image) => (Availability::Ready, Some(std::sync::Arc::new(image))),
                Err(_) => (Availability::AppimageUnavailable, None),
            }
        };
        #[cfg(not(target_os = "linux"))]
        let availability = availability(&current_version);
        Ok(Self(Mutex::new(Status {
            availability,
            #[cfg(target_os = "linux")]
            image,
            current_version,
            channel,
            phase: Phase::Idle,
            candidate: None,
            downloaded: 0,
            message: None,
            closing: false,
        })))
    }

    fn state(&self) -> MutexGuard<'_, Status> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Closing a window only hides it. A deliberate quit invalidates outstanding
    // requests. Once handoff starts, do not race an unrelated exit against it.
    pub(super) fn quit(&self) -> bool {
        let mut state = self.state();
        if state.phase == Phase::Installing {
            return false;
        }
        state.closing = true;
        true
    }

    fn snapshot(&self) -> Value {
        json!({"ok":true, "update": &*self.state()})
    }

    fn handle<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        host: &Desktop,
        action: Action,
    ) -> Result<Value, String> {
        let mut current = self.state();
        if matches!(action, Action::UpdateStatus {}) {
            return Ok(json!({"ok":true, "update": &*current}));
        }
        current.ensure_idle()?;
        let channel = current.channel;
        let task = match action {
            Action::UpdateStatus {} => unreachable!(),
            Action::OpenReleases {} => {
                drop(current);
                if !super::browser::open(RELEASES) {
                    return Err("无法打开 GitHub 发布页，请检查默认浏览器。".into());
                }
                return Ok(self.snapshot());
            }
            Action::SetUpdateChannel { channel } => {
                host.set_update_channel(channel.name())?;
                current.channel = channel;
                current.reset(Phase::Idle);
                return Ok(json!({"ok":true, "update": &*current}));
            }
            Action::CheckUpdate {} => {
                if current.availability != Availability::Ready {
                    return Err(UNAVAILABLE.into());
                }
                current.reset(Phase::Checking);
                drop(current);
                Operation::Check
            }
            Action::InstallUpdate {
                version,
                channel: selected,
                authorized,
            } => {
                current.start_download(selected, &version, authorized)?;
                drop(current);
                Operation::Install
            }
        };

        // Never hold the state mutex during network or signature work. Status
        // reads continue while all other actions are rejected.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.run(app, host, channel, task)
        }))
        .unwrap_or_else(|_| Err("更新操作未完成，请检查当前版本后重试。".into()));
        if let Err(error) = result {
            let mut current = self.state();
            current.reset(Phase::Failed);
            current.message = Some(error);
        }
        Ok(self.snapshot())
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn run<R: Runtime>(
        &self,
        _: &AppHandle<R>,
        _: &Desktop,
        _: Channel,
        _: Operation,
    ) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn run<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        host: &Desktop,
        channel: Channel,
        task: Operation,
    ) -> Result<(), String> {
        use tauri_plugin_updater::UpdaterExt;
        let version = self.state().current_version.clone();
        #[cfg(windows)]
        platform::installed(&version)?;
        #[cfg(target_os = "linux")]
        let image = self.state().image.clone().ok_or(UNAVAILABLE)?;
        #[cfg(target_os = "linux")]
        image.recheck()?;
        let public = key(channel)?;
        let name = channel.name();
        if matches!(task, Operation::Check) {
            let signed = manifest::parse(&transport::feed(name)?, name, public)?;
            let phase = compare(&version, &signed.version)?;
            let mut current = self.state();
            if current.closing {
                return Err(BUSY.into());
            }
            current.phase = phase;
            if phase == Phase::Available {
                current.candidate = Some(Offer {
                    version: signed.version.clone(),
                    notes: signed.notes.clone(),
                    size: signed.size,
                    signed: std::sync::Arc::new(signed),
                });
            }
            return Ok(());
        }

        let signed = self
            .state()
            .candidate
            .as_ref()
            .ok_or(INVALID)?
            .signed
            .clone();
        if compare(&version, &signed.version)? != Phase::Available {
            return Err(INVALID.into());
        }
        let builder = app
            .updater_builder()
            .target(manifest::CURRENT.target())
            .endpoints(vec![transport::endpoint(name)?])
            .map_err(|_| INVALID)?
            .pubkey(public);
        #[cfg(windows)]
        let builder = builder
            // Never replay argv, including --background, into an NSIS command.
            .clear_installer_args()
            .restart_after_install(false)
            .installer_args(["/R", "/ARGS"])
            // The plugin otherwise hides/destroys the tray before learning that
            // the OS failed to launch setup. Its success path exits directly.
            .on_before_exit(|| {});
        let update = builder
            .build()
            .map_err(|_| UNAVAILABLE)?
            .restore_update(signed.raw.clone())
            .map_err(|_| INVALID)?
            .ok_or(INVALID)?;
        if update.version != signed.version
            || update.download_url.as_str() != signed.url
            || update.signature != signed.signature
        {
            return Err(INVALID.into());
        }
        host.install_if_idle(|| {
            let _terminals = platform::exclusive()?;
            #[cfg(target_os = "linux")]
            image.lock()?;
            Ok(())
        })?;
        let bytes = transport::package(name, &signed, |n| self.state().downloaded = n)?;
        manifest::verify_package(&signed, &bytes, public)?;
        update
            .verify(&bytes)
            .map_err(|_| "更新包版本或签名校验失败，已取消安装。")?;
        // Reacquire both gates after downloading. The application remains
        // usable on every error, including OS refusal to start the installer.
        host.install_if_idle(|| {
            let _terminals = platform::exclusive()?;
            #[cfg(windows)]
            platform::installed(&version)?;
            #[cfg(target_os = "linux")]
            let _target = image.lock()?;
            if host.update_channel()? != name {
                return Err(INVALID.into());
            }
            {
                let mut current = self.state();
                if current.closing || current.phase != Phase::Downloading {
                    return Err(BUSY.into());
                }
                current.phase = Phase::Installing;
            }
            // restore_update requires a version-bound minisign signature.
            // install rechecks exactly these bytes before handing them to NSIS.
            #[cfg(target_os = "linux")]
            return image.install(&bytes);
            #[cfg(windows)]
            update
                .install(&bytes)
                .map_err(|_| "未能启动更新安装程序，请检查权限和可用空间。".to_owned())
        })
    }
}

enum Operation {
    Check,
    Install,
}

pub(super) fn handles(request: &Value) -> bool {
    matches!(
        request["op"].as_str(),
        Some(
            "update_status"
                | "set_update_channel"
                | "check_update"
                | "install_update"
                | "open_releases"
        )
    )
}

pub(super) fn dispatch<R: Runtime>(app: &AppHandle<R>, host: &Desktop, request: Value) -> Value {
    let run = || {
        let action = serde_json::from_value(request).map_err(|_| INVALID.to_owned())?;
        let controller = app.try_state::<Controller>().ok_or(UNAVAILABLE)?;
        controller.handle(app, host, action)
    };
    run().unwrap_or_else(|error| json!({"ok":false, "error":error}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer() -> Status {
        Status {
            current_version: "1.2.2".into(),
            channel: Channel::Preview,
            availability: Availability::Ready,
            phase: Phase::Available,
            candidate: Some(Offer {
                version: "1.2.3-preview.1".into(),
                notes: "Upgrade\nNotes".into(),
                size: 12,
                #[cfg(any(windows, target_os = "linux"))]
                signed: std::sync::Arc::new(manifest::tests::offer()),
            }),
            downloaded: 0,
            message: None,
            closing: false,
            #[cfg(target_os = "linux")]
            image: None,
        }
    }

    #[test]
    fn changing_channels_never_downgrades_a_newer_preview() {
        let preview = "1.2.3-preview.10";
        assert_eq!(compare(preview, "1.2.2"), Ok(Phase::Ahead));
        assert_eq!(compare(preview, "1.2.3"), Ok(Phase::Available));
        assert_eq!(compare(preview, "1.2.3-preview.9"), Ok(Phase::Ahead));
        assert_eq!(compare("1.2.3", preview), Ok(Phase::Ahead));
        assert_eq!(compare(preview, preview), Ok(Phase::Current));
        assert_eq!(compare("1.2.3", "1.2.3+other"), Ok(Phase::Current));
        assert!(compare("1.2.3", "latest").is_err());
    }

    #[test]
    fn installation_requires_explicit_consent_and_a_current_offer() {
        let mut state = offer();
        let version = "1.2.3-preview.1";
        assert!(
            state
                .start_download(Channel::Stable, version, true)
                .is_err()
        );
        assert!(
            state
                .start_download(Channel::Preview, "2.0.0", true)
                .is_err()
        );
        assert!(
            state
                .start_download(Channel::Preview, version, false)
                .is_err()
        );
        assert_eq!(state.phase, Phase::Available);
        state
            .start_download(Channel::Preview, version, true)
            .unwrap();
        assert_eq!(state.phase, Phase::Downloading);
        assert!(
            state
                .start_download(Channel::Preview, version, true)
                .is_err()
        );
        state.downloaded = 10;
        state.reset(Phase::Idle);
        assert!(state.candidate.is_none());
        assert_eq!(state.downloaded, 0);
        assert!(
            state
                .start_download(Channel::Preview, version, true)
                .is_err()
        );
    }

    #[test]
    fn quit_cancels_outstanding_work_but_cannot_race_handoff() {
        for phase in [Phase::Checking, Phase::Downloading, Phase::Installing] {
            let controller = Controller(Mutex::new(offer()));
            controller.state().phase = phase;
            assert!(controller.state().ensure_idle().is_err());
            assert_eq!(controller.quit(), phase != Phase::Installing);
            assert_eq!(controller.state().closing, phase != Phase::Installing);
            let public = controller.snapshot();
            assert!(public["update"].get("closing").is_none());
            assert!(public["update"]["candidate"].get("signed").is_none());
            controller.state().reset(Phase::Failed);
            assert_eq!(
                controller.state().ensure_idle().is_ok(),
                phase == Phase::Installing
            );
        }
    }
}
