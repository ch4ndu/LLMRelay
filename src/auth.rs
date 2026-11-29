use anyhow::{bail, Result};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

#[derive(Clone, Default)]
pub(crate) struct BootstrapIssuer(Arc<Mutex<Option<(String, Instant)>>>);

impl BootstrapIssuer {
    pub(crate) fn issue(&self) -> Result<String> {
        let secret = issue_secret();
        *self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("browser authentication unavailable"))? = Some((
            hash_secret(&secret),
            Instant::now() + Duration::from_secs(60),
        ));
        Ok(secret)
    }

    pub(crate) fn consume(&self, secret: &str) -> Result<()> {
        let mut pending = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("browser authentication unavailable"))?;
        let Some((hash, deadline)) = pending.as_ref() else {
            bail!("bootstrap credential is expired or already consumed")
        };
        if Instant::now() >= *deadline {
            *pending = None;
            bail!("bootstrap credential expired")
        }
        verify_secret(secret, hash)?;
        *pending = None;
        Ok(())
    }
}

pub(crate) fn issue_api_token() -> Result<String> {
    use std::io::Read;
    let mut bytes = [0_u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(hex::encode(bytes))
}

pub(crate) fn dashboard_bootstrap_url(
    address: &str,
    token: &str,
    activation: Option<&crate::domain::DesktopActivation>,
    desktop_stale: bool,
) -> Result<String> {
    use base64::Engine;
    let authority = address
        .strip_prefix("http://")
        .and_then(|value| value.rsplit_once(':'));
    if !authority.is_some_and(|(host, port)| {
        matches!(host, "127.0.0.1" | "localhost")
            && !port.is_empty()
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port > 0)
    }) {
        bail!("invalid local dashboard address")
    }
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid dashboard bootstrap credential")
    }
    let mut url = format!("{address}/#bootstrap={token}");
    if let Some(activation) = activation {
        activation.validate()?;
        url.push_str("&activation=");
        url.push_str(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(activation)?),
        );
    } else if desktop_stale {
        url.push_str("&desktop_stale=1");
    }
    Ok(url)
}

#[cfg(target_os = "macos")]
pub(crate) fn open_browser_blocking(url: &str) -> Result<()> {
    use std::ffi::c_void;
    type CFUrlRef = *const c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFURLCreateWithBytes(
            allocator: *const c_void,
            bytes: *const u8,
            length: isize,
            encoding: u32,
            base_url: CFUrlRef,
        ) -> CFUrlRef;
        fn CFRelease(value: *const c_void);
    }
    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSOpenCFURLRef(url: CFUrlRef, launched_url: *mut CFUrlRef) -> i32;
    }

    const UTF8: u32 = 0x0800_0100;
    let native_url = unsafe {
        CFURLCreateWithBytes(
            std::ptr::null(),
            url.as_ptr(),
            isize::try_from(url.len())?,
            UTF8,
            std::ptr::null(),
        )
    };
    if native_url.is_null() {
        bail!("could not construct the dashboard URL")
    }
    let status = unsafe { LSOpenCFURLRef(native_url, std::ptr::null_mut()) };
    unsafe { CFRelease(native_url) };
    browser_open_status(status)
}

#[cfg(any(target_os = "macos", test))]
fn browser_open_status(status: i32) -> Result<()> {
    if status != 0 {
        bail!("Launch Services could not open the dashboard (status {status})")
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn open_browser_blocking(_url: &str) -> Result<()> {
    bail!("automatic browser opening is supported only on macOS")
}

pub fn issue_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub fn hash_secret(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

pub fn verify_secret(secret: &str, expected_hex: &str) -> Result<()> {
    let actual = Sha256::digest(secret.as_bytes());
    let expected = hex::decode(expected_hex)?;
    if actual.as_slice().ct_eq(expected.as_slice()).unwrap_u8() != 1 {
        bail!("invalid role credential")
    }
    Ok(())
}

#[cfg(test)]
mod desktop_tests {
    use super::*;
    use crate::domain::{
        AttentionCategory, AttentionTarget, DesktopActivation, DesktopAttentionEntry,
        DesktopTarget, RoleKind,
    };

    #[test]
    fn desktop_bootstrap_url_preserves_activation_and_stale_state() {
        use base64::Engine;
        let address = "http://127.0.0.1:43100";
        let token = "ab".repeat(32);
        let plain = format!("{address}/#bootstrap={token}");
        assert_eq!(
            dashboard_bootstrap_url(address, &token, None, false).unwrap(),
            plain
        );
        assert_eq!(
            dashboard_bootstrap_url(address, &token, None, true).unwrap(),
            format!("{plain}&desktop_stale=1")
        );
        let mut activation = DesktopActivation {
            instance_key: "a".repeat(64),
            attention_id: "attention".into(),
            episode_key: format!("v1:{}", "b".repeat(64)),
        };
        let url = dashboard_bootstrap_url(address, &token, Some(&activation), false).unwrap();
        let encoded = url.strip_prefix(&format!("{plain}&activation=")).unwrap();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .unwrap();
        assert_eq!(bytes, serde_json::to_vec(&activation).unwrap());
        activation.instance_key.clear();
        assert!(dashboard_bootstrap_url(address, &token, Some(&activation), false).is_err());
        assert!(dashboard_bootstrap_url("https://localhost:43100", &token, None, false).is_err());
        assert!(dashboard_bootstrap_url(address, "escaped&desktop_stale=1", None, false).is_err());
        assert!(browser_open_status(0).is_ok());
        assert!(browser_open_status(-10814)
            .unwrap_err()
            .to_string()
            .contains("-10814"));
    }

    #[test]
    fn desktop_issuer_expiry_reuse_and_exact_task_episode() {
        let issuer = BootstrapIssuer::default();
        let first = issuer.issue().unwrap();
        let second = issuer.issue().unwrap();
        assert!(issuer.consume(&first).is_err());
        issuer.consume(&second).unwrap();
        assert!(issuer.consume(&second).is_err());
        let expired = issuer.issue().unwrap();
        issuer.0.lock().unwrap().as_mut().unwrap().1 = Instant::now();
        assert!(issuer
            .consume(&expired)
            .unwrap_err()
            .to_string()
            .contains("expired"));
        let root = "a".repeat(64);
        let target = |task: &str, revision| AttentionTarget::RoleSettings {
            project_id: "p".into(),
            task_id: task.into(),
            role: RoleKind::Manager,
            settings_revision: revision,
        };
        let episode = |task: &str, revision| {
            crate::workflow::desktop_episode_key(
                &root,
                &target(task, revision).desktop_episode_source().unwrap(),
            )
        };
        assert_ne!(episode("task-a", 1), episode("task-b", 1));
        let activation = DesktopActivation {
            instance_key: root.clone(),
            attention_id: "reused-id".into(),
            episode_key: episode("task-a", 1),
        };
        activation.validate().unwrap();
        let entry = |revision| DesktopAttentionEntry {
            attention_id: "reused-id".into(),
            category: AttentionCategory::Blocked,
            episode_key: Some(episode("task-a", revision)),
            target: Some(target("task-a", revision)),
        };
        assert!(matches!(
            activation.resolve(&root, "1", "boot", vec![entry(1)]),
            DesktopTarget::Current { .. }
        ));
        assert!(matches!(
            activation.resolve(&root, "1", "boot", vec![entry(2)]),
            DesktopTarget::Stale { .. }
        ));
        assert!(matches!(
            activation.resolve(&root, "1", "boot", vec![entry(1), entry(2)]),
            DesktopTarget::Stale { .. }
        ));
        assert!(matches!(
            activation.resolve(&"b".repeat(64), "1", "boot", vec![entry(1)]),
            DesktopTarget::Stale { .. }
        ));
        let mut ambiguous = entry(1);
        ambiguous.episode_key = None;
        assert!(matches!(
            activation.resolve(&root, "1", "boot", vec![ambiguous]),
            DesktopTarget::Stale { .. }
        ));
    }
}
