use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::Reply;

const SERVICE: &str = "dev.felixb.hey.desktop";
const ACCOUNT: &str = "saved-connection";

#[derive(Deserialize, Serialize)]
pub(crate) struct Credentials {
    pub url: String,
    pub token: String,
    pub headers: HashMap<String, String>,
}

fn entry() -> Reply<keyring::Entry> {
    keyring::Entry::new(SERVICE, ACCOUNT)
        .map_err(|_| "The system credential store is unavailable. Unlock it and try again.".into())
}

pub(crate) fn load() -> Reply<Option<Credentials>> {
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
    let payload =
        serde_json::to_vec(&credentials).map_err(|_| "Could not encode the connection.")?;
    entry()?
        .set_secret(&payload)
        .map_err(|_| "Could not save credentials in the system credential store.".into())
}

pub(crate) fn forget() -> Reply<()> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => {
            Err("Could not remove the saved connection from the system credential store.".into())
        }
    }
}
