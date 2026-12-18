//! API keys of the nexapps, kept in the desktop's keyring (the freedesktop
//! Secret Service: KWallet, GNOME Keyring, KeePassXC) and never in the config
//! file. Without a keyring they go to a file only its owner may read.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use zbus::{Connection, MatchRule, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const BUS: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const APP_ATTR: &str = "nexshot-app";

/// (session, parameters, value, content type), the Secret Service's secret.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

/// Keeps the key of `app`; replaces one kept before.
pub fn store(app: &str, key: &str) -> Result<()> {
    match zbus::block_on(keyring_store(app, key)) {
        Ok(()) => {
            // A key that once went to the file must not stay there.
            let _ = file_remove(app);
            Ok(())
        }
        Err(e) => {
            log::warn!("keyring: {e:#}; keeping the key in a private file");
            file_store(app, key)
        }
    }
}

/// The key of `app`, if one was kept.
pub fn load(app: &str) -> Option<String> {
    match zbus::block_on(keyring_load(app)) {
        Ok(Some(key)) => return Some(key),
        Ok(None) => {}
        Err(e) => log::warn!("keyring: {e:#}"),
    }
    file_load(app)
}

/// Forgets the key of `app`.
pub fn remove(app: &str) {
    if let Err(e) = zbus::block_on(keyring_remove(app)) {
        log::warn!("keyring: {e:#}");
    }
    let _ = file_remove(app);
}

fn attributes(app: &str) -> HashMap<&'static str, String> {
    HashMap::from([("application", "nexshot".to_string()), (APP_ATTR, app.to_string())])
}

async fn session(conn: &Connection) -> Result<OwnedObjectPath> {
    let reply = conn
        .call_method(Some(BUS), SERVICE_PATH, Some(SERVICE), "OpenSession", &("plain", Variant::from("")))
        .await
        .context("no keyring (Secret Service)")?;
    let (_, path): (OwnedVariant, OwnedObjectPath) = reply.body().deserialize()?;
    Ok(path)
}

/// Waits for a prompt of the keyring (unlocking it, mostly) unless there is none.
async fn prompt(conn: &Connection, path: OwnedObjectPath) -> Result<()> {
    if path.as_str() == "/" {
        return Ok(());
    }
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.Secret.Prompt")
        .member("Completed")
        .path(path.as_str())
        .build()?;
    let mut signals = MessageStream::for_match_rule(rule, conn, None).await?;
    conn.call_method(Some(BUS), &path, Some("org.freedesktop.Secret.Prompt"), "Prompt", &("",)).await?;
    let Some(msg) = signals.next().await else { bail!("the keyring prompt went away") };
    let (dismissed, _): (bool, OwnedVariant) = msg?.body().deserialize()?;
    if dismissed {
        bail!("the keyring stayed locked");
    }
    Ok(())
}

async fn unlock(conn: &Connection, objects: Vec<OwnedObjectPath>) -> Result<()> {
    if objects.is_empty() {
        return Ok(());
    }
    let reply = conn.call_method(Some(BUS), SERVICE_PATH, Some(SERVICE), "Unlock", &(objects,)).await?;
    let (_, p): (Vec<OwnedObjectPath>, OwnedObjectPath) = reply.body().deserialize()?;
    prompt(conn, p).await
}

async fn items(conn: &Connection, app: &str) -> Result<Vec<OwnedObjectPath>> {
    let reply = conn.call_method(Some(BUS), SERVICE_PATH, Some(SERVICE), "SearchItems", &(attributes(app),)).await?;
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = reply.body().deserialize()?;
    unlock(conn, locked.clone()).await?;
    Ok(unlocked.into_iter().chain(locked).collect())
}

async fn keyring_load(app: &str) -> Result<Option<String>> {
    let conn = Connection::session().await?;
    let found = items(&conn, app).await?;
    if found.is_empty() {
        return Ok(None);
    }
    let session = session(&conn).await?;
    let reply = conn
        .call_method(Some(BUS), SERVICE_PATH, Some(SERVICE), "GetSecrets", &(found.clone(), &session))
        .await?;
    let secrets: HashMap<OwnedObjectPath, Secret> = reply.body().deserialize()?;
    let value = found.iter().find_map(|p| secrets.get(p)).map(|s| s.2.clone());
    let _ = conn.call_method(Some(BUS), &session, Some("org.freedesktop.Secret.Session"), "Close", &()).await;
    Ok(value.map(|v| String::from_utf8_lossy(&v).into_owned()))
}

async fn keyring_store(app: &str, key: &str) -> Result<()> {
    let conn = Connection::session().await?;
    let reply = conn.call_method(Some(BUS), SERVICE_PATH, Some(SERVICE), "ReadAlias", &("default",)).await?;
    let collection: OwnedObjectPath = reply.body().deserialize()?;
    if collection.as_str() == "/" {
        bail!("the keyring has no default collection");
    }
    unlock(&conn, vec![collection.clone()]).await?;
    let session = session(&conn).await?;
    let mut props: HashMap<&str, Variant> = HashMap::new();
    props.insert("org.freedesktop.Secret.Item.Label", Variant::from(format!("nexshot: {app}")));
    props.insert("org.freedesktop.Secret.Item.Attributes", Variant::from(attributes(app)));
    let secret = (ObjectPath::from(&session), Vec::<u8>::new(), key.as_bytes().to_vec(), "text/plain");
    let reply = conn
        .call_method(Some(BUS), &collection, Some("org.freedesktop.Secret.Collection"), "CreateItem", &(props, secret, true))
        .await
        .context("CreateItem")?;
    let (_, p): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize()?;
    prompt(&conn, p).await?;
    let _ = conn.call_method(Some(BUS), &session, Some("org.freedesktop.Secret.Session"), "Close", &()).await;
    Ok(())
}

async fn keyring_remove(app: &str) -> Result<()> {
    let conn = Connection::session().await?;
    for item in items(&conn, app).await? {
        let reply = conn.call_method(Some(BUS), &item, Some("org.freedesktop.Secret.Item"), "Delete", &()).await?;
        let p: OwnedObjectPath = reply.body().deserialize()?;
        prompt(&conn, p).await?;
    }
    Ok(())
}

// --- The file for desktops without a keyring -----------------------------------------------------------------------

fn file_path() -> PathBuf {
    crate::config::Config::path().with_file_name("keys.toml")
}

fn file_read() -> HashMap<String, String> {
    std::fs::read_to_string(file_path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

fn file_write(keys: &HashMap<String, String>) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = file_path();
    if keys.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(toml::to_string(keys)?.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn file_store(app: &str, key: &str) -> Result<()> {
    let mut keys = file_read();
    keys.insert(app.to_string(), key.to_string());
    file_write(&keys).map_err(|e| anyhow!("keeping the key: {e}"))
}

fn file_load(app: &str) -> Option<String> {
    file_read().remove(app)
}

fn file_remove(app: &str) -> Result<()> {
    let mut keys = file_read();
    if keys.remove(app).is_some() { file_write(&keys) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Talks to the real keyring: `cargo test keyring -- --ignored`.
    #[test]
    #[ignore]
    fn keyring_round_trip() {
        let app = "selftest";
        zbus::block_on(keyring_store(app, "eins")).unwrap();
        zbus::block_on(keyring_store(app, "zwei")).unwrap();
        assert_eq!(zbus::block_on(keyring_load(app)).unwrap().as_deref(), Some("zwei"));
        zbus::block_on(keyring_remove(app)).unwrap();
        assert_eq!(zbus::block_on(keyring_load(app)).unwrap(), None);
    }
}
