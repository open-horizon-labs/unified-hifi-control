//! Seal handles with a process-local key. Authentication binds the exact room;
//! the adapter additionally checks session epoch, liveness and object type.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{
    aead::{Aead, Payload},
    ChaCha20Poly1305, Key, KeyInit, Nonce,
};
use serde_json::{json, Value};
use std::sync::LazyLock;
static CIPHER: LazyLock<ChaCha20Poly1305> =
    LazyLock::new(|| ChaCha20Poly1305::new(&Key::from(rand::random::<[u8; 32]>())));

fn seal(h: &Value, zone: &str) -> Result<Value> {
    let nonce = rand::random::<[u8; 12]>();
    let mut bytes = nonce.to_vec();
    let plain = serde_json::to_vec(h)?;
    bytes.extend(
        CIPHER
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &plain,
                    aad: zone.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("reference unavailable"))?,
    );
    Ok(Value::String(URL_SAFE_NO_PAD.encode(bytes)))
}
fn open(v: &Value, zone: &str) -> Result<Value> {
    let token = v
        .as_str()
        .filter(|s| (38..=1024).contains(&s.len()))
        .context("expected an opaque music reference")?;
    let bytes = URL_SAFE_NO_PAD.decode(token)?;
    let (nonce, msg) = bytes.split_at(12);
    let plain = CIPHER
        .decrypt(
            &Nonce::try_from(nonce)?,
            Payload {
                msg,
                aad: zone.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("invalid or expired reference; refresh the selection"))?;
    let h: Value = serde_json::from_slice(&plain)?;
    if h.get("handle").is_some() {
        Ok(h)
    } else {
        Ok(json!({"handle":h}))
    }
}

pub(super) fn publish(v: &mut Value, zone: &str) -> Result<()> {
    if v.get("epoch").is_some() && v.get("oid").is_some() {
        *v = seal(v, zone)?;
        return Ok(());
    }
    match v {
        Value::Array(rows) => {
            for row in rows {
                publish(row, zone)?
            }
        }
        Value::Object(fields) => {
            if fields
                .get("target")
                .is_some_and(|t| t.get("handle").is_some() && t.get("revision").is_some())
            {
                let target = fields.remove("target").context("missing target")?;
                fields.insert("playlist_ref".into(), seal(&target, zone)?);
                fields.insert("item_ref".into(), seal(&target["handle"], zone)?);
            }
            if let Some(h) = fields.remove("handle") {
                fields.insert("item_ref".into(), seal(&h, zone)?);
            }
            if fields
                .get("guard")
                .is_some_and(|g| g.get("queue").is_some())
            {
                let guard = fields.remove("guard").context("missing guard")?;
                fields.insert("queue_ref".into(), seal(&guard["queue"], zone)?);
                fields.insert("queue_revision".into(), guard["revision"].clone());
            }
            for value in fields.values_mut() {
                publish(value, zone)?
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether `token` was sealed here for `zone`, so a caller can tell a catalog
/// ref missing its fields from a ref nobody minted.
pub(super) fn is_sealed(token: &str, zone: &str) -> bool {
    open(&Value::String(token.into()), zone).is_ok()
}

pub(super) fn resolve(v: &mut Value, zone: &str) -> Result<()> {
    match v {
        Value::Array(rows) => {
            for row in rows {
                resolve(row, zone)?
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                ensure!(
                    !matches!(
                        key.as_str(),
                        "handle" | "epoch" | "oid" | "$ref" | "zone_id"
                    ),
                    "invalid private or routing field"
                );
                if value.is_null() {
                    continue;
                }
                if key == "genres" && value.is_object() {
                    for list in value
                        .as_object_mut()
                        .context("invalid genre filters")?
                        .values_mut()
                    {
                        for r in list.as_array_mut().context("expected genre references")? {
                            *r = open(r, zone)?
                        }
                    }
                } else if key.ends_with("_ref") {
                    *value = open(value, zone)?
                } else if key.ends_with("_refs") {
                    for r in value.as_array_mut().context("expected reference array")? {
                        *r = open(r, zone)?
                    }
                } else {
                    resolve(value, zone)?
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refs_reject_wrong_room_tampering_and_raw_injection() {
        let h = json!({"epoch":17,"oid":u64::MAX});
        let mut item = json!({"handle":h,"guard":{"queue":h,"revision":"snap"}});
        publish(&mut item, "roon:a").unwrap();
        assert!(item.get("handle").is_none());
        assert_eq!(item["queue_revision"], "snap");
        let token = item["item_ref"].as_str().unwrap();
        assert!(is_sealed(token, "roon:a"));
        assert!(!is_sealed(token, "roon:b"));
        assert!(!is_sealed("ref_AAAAAAAAAAAAAAAAAAAAAA", "roon:a"));
        assert!(resolve(&mut item.clone(), "roon:b").is_err());
        let mut bad = item.clone();
        bad["queue_ref"] = json!("X".repeat(59));
        assert!(resolve(&mut bad, "roon:a").is_err());
        resolve(&mut item, "roon:a").unwrap();
        assert_eq!(item["item_ref"]["handle"], h);
        assert_eq!(item["queue_ref"]["handle"], h);
        assert!(resolve(&mut json!({"item_ref":{"handle":h}}), "roon:a").is_err());
    }
}
