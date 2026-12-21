use std::{collections::HashMap, sync::Mutex};

use serde::{Deserialize, Serialize};

use crate::Reply;

// A refresh from a running session must not overwrite newly saved credentials
// or recreate an entry after the user forgets it.
static STORE: Mutex<()> = Mutex::new(());

const SERVICE: &str = "dev.felixb.hey.desktop";
const ACCOUNT: &str = "saved-connection";

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Credentials {
    pub url: String,
    pub headers: HashMap<String, String>,
    #[serde(flatten)]
    pub auth: Auth,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Auth {
    Token { token: String },
    Workos { workos: Workos },
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Workos {
    pub client_id: String,
    pub refresh_token: String,
}

fn entry() -> Reply<keyring::Entry> {
    keyring::Entry::new(SERVICE, ACCOUNT)
        .map_err(|_| "The system credential store is unavailable. Unlock it and try again.".into())
}

pub(crate) fn load() -> Reply<Option<Credentials>> {
    let _guard = STORE.lock().map_err(|_| "Credential store is busy.")?;
    load_unlocked()
}

fn load_unlocked() -> Reply<Option<Credentials>> {
    match entry()?.get_secret() {
        Ok(payload) => serde_json::from_slice(&payload).map(Some).map_err(|_| {
            "The saved connection is unreadable. Enter your credentials again.".into()
        }),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => {
            Err("Could not read the saved connection from the system credential store.".into())
        }
    }
}

pub(crate) fn save(credentials: Credentials) -> Reply<()> {
    let _guard = STORE.lock().map_err(|_| "Credential store is busy.")?;
    save_unlocked(&credentials)
}

pub(crate) fn rotate(previous: Credentials, next: Credentials) -> Reply<bool> {
    let _guard = STORE.lock().map_err(|_| "Credential store is busy.")?;
    rotate_if_current(load_unlocked()?.as_ref(), &previous, &next, save_unlocked)
}

fn rotate_if_current(
    stored: Option<&Credentials>,
    previous: &Credentials,
    next: &Credentials,
    save: impl FnOnce(&Credentials) -> Reply<()>,
) -> Reply<bool> {
    if stored == Some(next) {
        // A previous attempt may have completed even if its caller was dropped.
        return Ok(true);
    }
    if stored != Some(previous) {
        return Ok(false);
    }
    save(next)?;
    Ok(true)
}

fn save_unlocked(credentials: &Credentials) -> Reply<()> {
    let payload =
        serde_json::to_vec(credentials).map_err(|_| "Could not encode the connection.")?;
    entry()?
        .set_secret(&payload)
        .map_err(|_| "Could not save credentials in the system credential store.".into())
}

pub(crate) fn forget() -> Reply<()> {
    let _guard = STORE.lock().map_err(|_| "Credential store is busy.")?;
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => {
            Err("Could not remove the saved connection from the system credential store.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_only_writes_when_the_previous_credential_is_still_saved() {
        let token = |value: &str| Credentials {
            url: "https://hey.example/".into(),
            headers: HashMap::new(),
            auth: Auth::Token {
                token: value.into(),
            },
        };
        let previous = token("previous");
        let next = token("next");
        let replacement = token("replacement");
        let never_write = |_: &Credentials| panic!("overwrote the store");
        for stored in [None, Some(&replacement)] {
            assert!(!rotate_if_current(stored, &previous, &next, never_write).unwrap());
        }
        assert!(rotate_if_current(Some(&next), &previous, &next, never_write).unwrap());
        assert!(
            rotate_if_current(Some(&previous), &previous, &next, |saved| {
                assert!(saved == &next);
                Ok(())
            })
            .unwrap()
        );
    }

    #[test]
    fn legacy_token_and_proxy_headers_keep_their_saved_shape() {
        let payload = serde_json::json!({
            "url": "https://hey.example/", "token": "old-token",
            "headers": {"CF-Access-Client-Secret": "proxy-secret"}
        });
        let credentials: Credentials = serde_json::from_value(payload.clone()).unwrap();
        assert!(matches!(&credentials.auth, Auth::Token { token } if token == "old-token"));
        assert_eq!(serde_json::to_value(credentials).unwrap(), payload);
    }

    #[test]
    fn saved_workos_credentials_round_trip_without_an_access_token() {
        let payload = serde_json::json!({
            "url": "https://hey.example/", "headers": {},
            "workos": {"client_id": "client_Test", "refresh_token": "private"}
        });
        let credentials: Credentials = serde_json::from_value(payload.clone()).unwrap();
        assert!(
            matches!(&credentials.auth, Auth::Workos { workos } if workos.client_id == "client_Test")
        );
        assert_eq!(serde_json::to_value(credentials).unwrap(), payload);
        let mut mixed = payload;
        mixed["token"] = serde_json::json!("must-not-downgrade");
        assert!(serde_json::from_value::<Credentials>(mixed).is_err());
    }
}
