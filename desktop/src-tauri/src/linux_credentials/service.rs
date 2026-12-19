//! Query only service registration, the default alias and its Locked property.
//! No vault entries, test writes, unlock prompts or daemon launches during diagnosis.
use gio::{
    DBusCallFlags, DBusConnection, DBusConnectionFlags, DBusError, IOErrorEnum,
    glib::{self, Variant, variant::ObjectPath},
    prelude::*,
};
use serde::Serialize;
use std::{env, path::Path, time::Duration};

const BUS: &str = "org.freedesktop.DBus";
const SECRETS: &str = "org.freedesktop.secrets";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Service {
    NoSession,
    Missing,
    Inactive,
    Unconfigured,
    Locked,
    Ready,
    Denied,
    Unavailable,
}

fn failure(e: glib::Error) -> Service {
    if e.matches(DBusError::AccessDenied)
        || e.matches(DBusError::AuthFailed)
        || e.matches(IOErrorEnum::PermissionDenied)
    {
        Service::Denied
    } else if DBusError::remote_error(&e).as_deref()
        == Some("org.freedesktop.Secret.Error.IsLocked")
    {
        Service::Locked
    } else {
        Service::Unavailable
    }
}

// Restrict the transport just as we do for secret-tool. Don't let GIO autolaunch
// a private bus or invoke a helper if the user's desktop session is unavailable.
fn session_address() -> Option<String> {
    if let Some(address) = env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        let address = address.into_string().ok()?;
        return (address.starts_with("unix:") && !address.contains(';')).then_some(address);
    }
    let dir = env::var_os("XDG_RUNTIME_DIR")?;
    let path = Path::new(&dir).join("bus");
    if !path.is_absolute() {
        return None;
    }
    Some(format!(
        "unix:path={}",
        gio::dbus_address_escape_value(path.to_str()?)
    ))
}

pub(super) fn check(activate: bool) -> Service {
    inspect(activate).unwrap_or_else(|state| state)
}

fn inspect(activate: bool) -> Result<Service, Service> {
    let address = session_address().ok_or(Service::NoSession)?;
    let cancel = gio::Cancellable::new();
    let timer = cancel.clone();
    glib::timeout_add_once(Duration::from_secs(5), move || timer.cancel());
    let bus = DBusConnection::for_address_sync(
        &address,
        DBusConnectionFlags::AUTHENTICATION_CLIENT | DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        Some(&cancel),
    )
    .map_err(|e| match failure(e) {
        Service::Denied => Service::Denied,
        _ => Service::NoSession,
    })?;
    let call = |name, path, interface, method, args: Option<Variant>| {
        bus.call_sync(
            Some(name),
            path,
            interface,
            method,
            args.as_ref(),
            None,
            DBusCallFlags::NO_AUTO_START,
            4000,
            Some(&cancel),
        )
        .map_err(failure)
    };
    let registration = |method, args| call(BUS, "/org/freedesktop/DBus", BUS, method, args);
    let (owned,) = registration("NameHasOwner", Some((SECRETS,).to_variant()))?
        .get::<(bool,)>()
        .ok_or(Service::Unavailable)?;
    if !owned {
        let (names,) = registration("ListActivatableNames", None)?
            .get::<(Vec<String>,)>()
            .ok_or(Service::Unavailable)?;
        if !names.iter().any(|name| name == SECRETS) {
            // A newly installed service may not have been picked up by this
            // login session yet. Reinstalling it won't fix registration.
            for path in [
                "/usr/share/dbus-1/services/org.freedesktop.secrets.service",
                "/usr/bin/gnome-keyring-daemon",
            ] {
                if Path::new(path).try_exists().unwrap_or(true) {
                    return Ok(Service::Unavailable);
                }
            }
            return Ok(Service::Missing);
        }
        if !activate {
            return Ok(Service::Inactive);
        }
        registration("StartServiceByName", Some((SECRETS, 0u32).to_variant()))?;
    }
    let (collection,) = call(
        SECRETS,
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
        "ReadAlias",
        Some(("default",).to_variant()),
    )?
    .get::<(ObjectPath,)>()
    .ok_or(Service::Unavailable)?;
    if collection.as_str() == "/" {
        return Ok(Service::Unconfigured);
    }
    let (locked,) = call(
        SECRETS,
        collection.as_str(),
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(("org.freedesktop.Secret.Collection", "Locked").to_variant()),
    )?
    .get::<(Variant,)>()
    .ok_or(Service::Unavailable)?;
    match locked.get::<bool>() {
        Some(true) => Ok(Service::Locked),
        Some(false) => Ok(Service::Ready),
        None => Err(Service::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denial_lock_and_transport_failure_are_not_missing_services() {
        for (name, expected) in [
            ("org.freedesktop.DBus.Error.AccessDenied", Service::Denied),
            ("org.freedesktop.DBus.Error.AuthFailed", Service::Denied),
            ("org.freedesktop.Secret.Error.IsLocked", Service::Locked),
            ("org.freedesktop.DBus.Error.NoReply", Service::Unavailable),
        ] {
            let error = DBusError::new_for_dbus_error(name, "private diagnostic");
            assert_eq!(failure(error), expected);
        }
    }
}
