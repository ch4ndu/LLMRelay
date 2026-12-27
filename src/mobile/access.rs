use super::transport::{self, Failure, Identity, Project};
use crate::operations::Application;
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use rustls::crypto::ring;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Feature {
    Monitor,
    Guidance,
    Permission,
    History,
    Review,
    Output,
    Feedback,
    Chat,
    Draft,
    Start,
    Schedule,
    Control,
    Publish,
    Merge,
}

impl Feature {
    fn permitted(self, features: &[Feature]) -> bool {
        features.contains(&self)
            && (!matches!(self, Self::Feedback | Self::Publish | Self::Merge)
                || features.contains(&Self::Review))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub interface: String,
    pub address: Ipv4Addr,
    pub port: u16,
    #[serde(
        default,
        deserialize_with = "super::network::non_null_tunnel",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) tailscale: Option<super::network::Tunnel>,
    pub projects: Vec<String>,
    pub features: Vec<Feature>,
}

impl Config {
    fn valid(&self, projects: &[Project]) -> bool {
        self.port != 0
            && self.address.is_private()
            && self.tailscale.as_ref().is_none_or(|route| route.valid())
            && (1..=64).contains(&self.projects.len())
            && self.projects.iter().collect::<HashSet<_>>().len() == self.projects.len()
            && self
                .projects
                .iter()
                .all(|id| projects.iter().any(|p| &p.project == id))
            && self.features.contains(&Feature::Monitor)
            && self.features.iter().all(|feature| {
                super::companion::AVAILABLE.contains(feature) && feature.permitted(&self.features)
            })
            && self.features.iter().collect::<HashSet<_>>().len() == self.features.len()
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Admin {
    Status {},
    Enable { confirmed: bool, config: Config },
    Enroll { confirmed: bool },
    Approve { confirmed: bool, pending: String },
    Revoke { confirmed: bool, grant: String },
    Disable { confirmed: bool },
    Deliveries {},
    CheckOutcome { operation: String },
}

pub(super) fn identity(app: &Application) -> Identity {
    Identity {
        instance: app.paths.root_key(),
        boot: app.service_boot_id().into(),
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| Failure::Blocked)?;
    Ok(bytes)
}

struct Verifier([u8; 32]);

impl Verifier {
    fn issue() -> Result<(Self, String)> {
        let secret = hex::encode(random::<32>()?);
        Ok((Self(Sha256::digest(secret.as_bytes()).into()), secret))
    }

    fn matches(&self, secret: &str) -> bool {
        secret.len() == 64 && bool::from(self.0.ct_eq(&Sha256::digest(secret.as_bytes())[..]))
    }
}

struct Enrollment {
    verifier: Verifier,
    expires: i64,
    deadline: Instant,
    remaining: u8,
    pending: Option<Approval>,
}

#[derive(Serialize)]
struct Approval {
    pending: String,
    device: String,
    comparison: String,
    #[serde(skip)]
    approved: bool,
    #[serde(rename = "expiresAt")]
    expires: i64,
}

impl Enrollment {
    fn check(&mut self, secret: &str) -> Result<()> {
        ensure!(
            self.remaining > 0 && now() < self.expires && Instant::now() < self.deadline,
            Failure::Expired
        );
        if !self.verifier.matches(secret) {
            self.remaining -= 1;
            return Err(Failure::Unauthorized.into());
        }
        Ok(())
    }
}

pub(super) fn now() -> i64 {
    Utc::now().timestamp_millis()
}

#[derive(Clone)]
pub(crate) struct Scope {
    pub grant: String,
    pub config: Config,
    pub active: Arc<RwLock<bool>>,
}

impl Scope {
    pub fn authorize(&self) -> Result<RwLockReadGuard<'_, bool>> {
        let guard = self.active.read().map_err(|_| Failure::Blocked)?;
        ensure!(*guard, Failure::Revoked);
        Ok(guard)
    }

    pub fn allows(&self, project: &str, feature: Feature) -> bool {
        self.config.projects.iter().any(|p| p == project)
            && feature.permitted(&self.config.features)
    }
}

struct Device {
    scope: Scope,
    verifier: Verifier,
    label: String,
    contact: i64,
}

pub(super) struct Enabled {
    store: crate::store::Store,
    pub(super) config: Config,
    fingerprint: String,
    enrollment: Option<Enrollment>,
    device: Option<Device>,
}

impl Enabled {
    fn expire(&mut self) {
        if self
            .enrollment
            .as_ref()
            .is_some_and(|e| e.remaining == 0 || now() >= e.expires || Instant::now() >= e.deadline)
        {
            self.enrollment = None;
        }
    }

    fn enroll(&mut self, host: &Identity) -> Result<Value> {
        self.expire();
        ensure!(
            self.device.is_none() && self.enrollment.is_none(),
            Failure::Busy
        );
        let (verifier, offer) = Verifier::issue()?;
        let expires = now() + 120_000;
        self.enrollment = Some(Enrollment {
            verifier,
            expires,
            deadline: Instant::now() + Duration::from_secs(120),
            remaining: 8,
            pending: None,
        });
        let mut code = json!({"version":1,"host":host,"address":self.config.address,"port":self.config.port,
            "fingerprint":self.fingerprint,"offer":offer,"expiresAt":expires});
        if let Some(tunnel) = &self.config.tailscale {
            code["tailscale"] = json!(tunnel);
        }
        Ok(code)
    }

    pub(super) fn pair(
        &mut self,
        offer: &str,
        device: String,
        tunnel: Option<super::network::Tunnel>,
    ) -> Result<Value> {
        ensure!(tunnel == self.config.tailscale, Failure::Invalid);
        ensure!(
            device.len() <= 64 && super::summary::id(&device),
            Failure::Invalid
        );
        let entry = self.enrollment.as_mut().context(Failure::Expired)?;
        ensure!(entry.pending.is_none(), Failure::Replaced);
        entry.check(offer)?;
        let (verifier, exchange) = Verifier::issue()?;
        let comparison = format!("{:06}", u64::from_be_bytes(random()?) % 1_000_000);
        entry.verifier = verifier;
        entry.pending = Some(Approval {
            pending: Uuid::new_v4().to_string(),
            device,
            comparison: comparison.clone(),
            approved: false,
            expires: entry.expires,
        });
        Ok(json!({"exchange":exchange,"comparison":comparison,"expiresAt":entry.expires}))
    }

    fn approve(&mut self, pending: &str) -> Result<()> {
        self.expire();
        let item = self
            .enrollment
            .as_mut()
            .and_then(|e| e.pending.as_mut())
            .context(Failure::Expired)?;
        ensure!(item.pending == pending && !item.approved, Failure::Replaced);
        item.approved = true;
        Ok(())
    }

    pub(super) fn claim(&mut self, exchange: &str) -> Result<Value> {
        let entry = self.enrollment.as_mut().context(Failure::Expired)?;
        let approval = entry.pending.as_ref().context(Failure::Unauthorized)?;
        let approved = approval.approved;
        entry.check(exchange)?;
        ensure!(approved, Failure::Pending);
        let (verifier, credential) = Verifier::issue()?;
        let grant = Uuid::new_v4().to_string();
        let label = entry.pending.take().context(Failure::Expired)?.device;
        self.enrollment = None;
        self.device = Some(Device {
            scope: Scope {
                grant: grant.clone(),
                config: self.config.clone(),
                active: Arc::new(RwLock::new(true)),
            },
            verifier,
            label,
            contact: now(),
        });
        Ok(json!({"grant":grant,"credential":credential,"features":self.config.features}))
    }
}

#[derive(Default)]
pub(super) struct Access {
    pub(super) reviews: super::delivery::Reviews,
    enabled: Option<Enabled>,
    revoked: VecDeque<(String, Verifier)>,
    error: Option<Failure>,
}

impl Access {
    pub(super) fn enabled(&mut self) -> Result<&mut Enabled> {
        self.enabled.as_mut().context(Failure::Unauthorized)
    }

    fn revoke(&mut self) -> Result<Option<(crate::store::Store, String)>> {
        if let Some(enabled) = &mut self.enabled {
            enabled.enrollment = None;
            if let Some(device) = enabled.device.take() {
                *device.scope.active.write().map_err(|_| Failure::Blocked)? = false;
                self.reviews.lock().map_err(|_| Failure::Blocked)?.take();
                let grant = device.scope.grant;
                self.revoked.push_front((grant.clone(), device.verifier));
                self.revoked.truncate(8);
                return Ok(Some((enabled.store.clone(), grant)));
            }
        }
        Ok(None)
    }

    pub(super) fn authenticate(&mut self, grant: &str, credential: &str) -> Result<Scope> {
        if self
            .revoked
            .iter()
            .any(|(id, v)| id == grant && v.matches(credential))
        {
            return Err(Failure::Revoked.into());
        }
        let device = self
            .enabled()?
            .device
            .as_mut()
            .context(Failure::Unauthorized)?;
        ensure!(
            device.scope.grant == grant && device.verifier.matches(credential),
            Failure::Unauthorized
        );
        device.contact = now();
        Ok(device.scope.clone())
    }
}

#[derive(Default)]
struct Control {
    started: bool,
    listener: Option<transport::Listener>,
}

enum EndAccess<'a> {
    Revoke(&'a str),
    Close(Option<Failure>),
}

#[derive(Default)]
pub(crate) struct Runtime {
    #[cfg(test)]
    pub(super) transfers: std::sync::OnceLock<super::delivery::TransferScript>,
    control: Mutex<Control>,
    pub(super) access: Mutex<Access>,
    pub(crate) jobs: super::receipts::Workers,
}

impl Runtime {
    pub(crate) fn guidance_scope(&self, project: &str) -> Result<Option<Scope>> {
        let access = self.access.lock().map_err(|_| Failure::Blocked)?;
        Ok(access
            .enabled
            .as_ref()
            .and_then(|enabled| enabled.device.as_ref())
            .map(|device| &device.scope)
            .filter(|scope| scope.allows(project, Feature::Guidance))
            .cloned())
    }

    pub(crate) fn start(&self) {
        if let Ok(mut control) = self.control.lock() {
            control.started = true;
        }
    }

    // A claim holds SQLite then the grant read guard. Fence new claims first
    // and release both the writer and the access mutex before taking SQLite.
    fn end_access(&self, request: EndAccess<'_>) -> Result<()> {
        let retired = {
            let mut access = self.access.lock().map_err(|_| Failure::Blocked)?;
            match request {
                EndAccess::Revoke(grant) => {
                    ensure!(
                        access
                            .enabled()?
                            .device
                            .as_ref()
                            .is_some_and(|d| d.scope.grant == grant),
                        Failure::Replaced
                    );
                    access.revoke()?
                }
                EndAccess::Close(error) => {
                    let retired = access.revoke()?;
                    access.enabled = None;
                    access.error = error;
                    retired
                }
            }
        };
        if let Some((store, grant)) = retired {
            store.retire_phone_grant(&grant)?;
        }
        Ok(())
    }

    pub(super) fn failed(&self) {
        if self
            .end_access(EndAccess::Close(Some(Failure::Blocked)))
            .is_err()
        {
            tracing::warn!("Mobile listener closed with unsettled access state");
        }
    }

    fn enroll(&self, app: &Application, host: &Identity) -> Result<Value> {
        // Even if SQLite was unavailable at revocation, the old grant stays
        // fenced. Finish its cleanup before a new device can claim an offer.
        let last = self
            .access
            .lock()
            .map_err(|_| Failure::Blocked)?
            .revoked
            .front()
            .map(|(id, _)| id.clone());
        if let Some(grant) = last {
            app.store.retire_phone_grant(&grant)?;
        }
        self.access
            .lock()
            .map_err(|_| Failure::Blocked)?
            .enabled()?
            .enroll(host)
    }

    pub(crate) async fn shutdown(self: &Arc<Self>) {
        let runtime = self.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || {
                let mut control = runtime.control.lock().unwrap_or_else(|e| e.into_inner());
                control.started = false;
                let closed = runtime.stop(&mut control);
                runtime.jobs.wait()?;
                closed
            })
            .await,
            Ok(Ok(()))
        ) {
            tracing::error!("Mobile listener shutdown failed");
        }
    }

    fn stop(&self, control: &mut Control) -> Result<()> {
        let closed = self.end_access(EndAccess::Close(None));
        if let Some(listener) = control.listener.take() {
            listener.stop()?;
        }
        closed
    }

    // Native requests run on the existing blocking control path. Never join a
    // listener with the access lock held or read SQLite under that lock.
    pub(crate) fn admin(&self, app: &Application, body: Value) -> Result<Value> {
        let request: Admin = serde_json::from_value(body)?;
        let lookup = match &request {
            Admin::Deliveries {} => Some(None),
            Admin::CheckOutcome { operation } => {
                ensure!(super::summary::id(operation), Failure::Invalid);
                Some(Some(operation.as_str()))
            }
            _ => None,
        };
        if let Some(operation) = lookup {
            let started = self.control.lock().map_err(|_| Failure::Blocked)?.started;
            ensure!(started && !app.is_draining(), Failure::Blocked);
            let data = match operation {
                Some(id) => super::receipts::readback(app, id)?,
                None => super::delivery::readback(app, None)?,
            };
            return Ok(json!({"host":identity(app),"deliveries":data}));
        }
        let mut control = self.control.lock().map_err(|_| Failure::Blocked)?;
        let host = identity(app);
        let mut offer = None;
        let outcome = (|| -> Result<()> {
            if matches!(request, Admin::Disable { confirmed: true }) {
                return self.stop(&mut control);
            }
            ensure!(control.started && !app.is_draining(), Failure::Blocked);
            if let Admin::Enable {
                confirmed: true,
                ref config,
            } = request
            {
                ensure!(
                    self.access
                        .lock()
                        .map_err(|_| Failure::Blocked)?
                        .enabled
                        .is_none(),
                    Failure::Busy
                );
                self.stop(&mut control)?;
                ensure!(
                    config.valid(&super::summary::projects(&*app.store.lock()?, None)?),
                    Failure::Invalid
                );
                // A service crash can end a pairing without running close.
                app.store.retire_prior_phone_boots(app.service_boot_id())?;
                let mut access = self.access.lock().map_err(|_| Failure::Blocked)?;
                let mut config = config.clone();
                let (listener, fingerprint) = transport::listen(app, &mut config)?;
                access.enabled = Some(Enabled {
                    store: app.store.clone(),
                    config,
                    fingerprint,
                    enrollment: None,
                    device: None,
                });
                control.listener = Some(listener);
                return Ok(());
            }
            if let Admin::Revoke {
                confirmed: true,
                ref grant,
            } = request
            {
                return self.end_access(EndAccess::Revoke(grant));
            }
            if matches!(request, Admin::Enroll { confirmed: true }) {
                offer = Some(self.enroll(app, &host)?);
                return Ok(());
            }
            let mut access = self.access.lock().map_err(|_| Failure::Blocked)?;
            match request {
                Admin::Status {} => (),
                Admin::Approve {
                    confirmed: true,
                    pending,
                } => access.enabled()?.approve(&pending)?,
                _ => return Err(Failure::Invalid.into()),
            }
            Ok(())
        })();
        let projects = super::summary::projects(&*app.store.lock()?, None)?;
        let interfaces = super::network::inventory();
        let mut status = json!({"host":host,"enabled":false,"projects":projects,
            "features":super::companion::AVAILABLE,
            "interfaces":[], "tunnels":[]});
        if let Ok(links) = &interfaces {
            status["interfaces"] = json!(links.lan);
            status["tunnels"] = json!(links.tunnels);
        }
        let mut access = self.access.lock().map_err(|_| Failure::Blocked)?;
        if let Some(enabled) = &mut access.enabled {
            enabled.expire();
            status["enabled"] = json!(true);
            status["config"] = json!(enabled.config);
            status["listening"] = json!(control
                .listener
                .as_ref()
                .context(Failure::Blocked)?
                .addresses());
            if let Some(offer) = offer {
                status["offer"] = offer;
            }
            if let Some(pending) = enabled
                .enrollment
                .as_ref()
                .and_then(|e| e.pending.as_ref())
                .filter(|p| !p.approved)
            {
                status["pending"] = json!(pending);
            }
            if let Some(device) = &enabled.device {
                status["device"] = json!({"grant":device.scope.grant,"device":device.label,"lastContact":device.contact});
            }
        }
        if let Some(error) = outcome
            .err()
            .or_else(|| interfaces.err())
            .map(failure)
            .or(access.error)
        {
            status["error"] = json!(error);
        }
        Ok(status)
    }
}

pub(super) fn failure(error: anyhow::Error) -> Failure {
    error
        .downcast_ref::<Failure>()
        .copied()
        .unwrap_or(Failure::Blocked)
}

#[cfg(test)]
impl Runtime {
    // Exercise production pairing and revocation without opening a listener.
    pub(super) fn pair_fixture(&self, app: &Application) -> Result<Scope> {
        let mut access = self.access.lock().unwrap();
        access.enabled.get_or_insert_with(|| Enabled {
            store: app.store.clone(),
            config: super::tests::scope().config,
            fingerprint: "a".repeat(64),
            enrollment: None,
            device: None,
        });
        drop(access);
        let offer = self.enroll(app, &identity(app))?;
        let mut access = self.access.lock().unwrap();
        let enabled = access.enabled()?;
        let pending = enabled.pair(offer["offer"].as_str().unwrap(), "Fixture".into(), None)?;
        let id = enabled
            .enrollment
            .as_ref()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .pending
            .clone();
        enabled.approve(&id)?;
        let device = enabled.claim(pending["exchange"].as_str().unwrap())?;
        access.authenticate(
            device["grant"].as_str().unwrap(),
            device["credential"].as_str().unwrap(),
        )
    }

    pub(super) fn revoke_fixture(&self, grant: &str) -> Result<()> {
        self.end_access(EndAccess::Revoke(grant))
    }
}

#[cfg(test)]
#[test]
fn last_listener_loss_revokes_the_device_and_invalidates_pending_pairing() -> Result<()> {
    let runtime = Runtime::default();
    let host = Identity {
        instance: "mac".into(),
        boot: "boot".into(),
    };
    let store = crate::store::Store::open(std::path::Path::new(":memory:"))?;
    let enable = || Enabled {
        store: store.clone(),
        config: super::tests::scope().config,
        fingerprint: "a".repeat(64),
        enrollment: None,
        device: None,
    };
    let offer = {
        let mut access = runtime.access.lock().unwrap();
        access.enabled = Some(enable());
        access.enabled()?.enroll(&host)?
    };
    runtime.failed();
    let paired = {
        let mut access = runtime.access.lock().unwrap();
        assert!(access.enabled.is_none() && matches!(access.error, Some(Failure::Blocked)));
        access.enabled = Some(enable());
        let enabled = access.enabled()?;
        let next = enabled.enroll(&host)?;
        assert!(enabled
            .pair(offer["offer"].as_str().unwrap(), "Old".into(), None)
            .is_err());
        let pending = enabled.pair(next["offer"].as_str().unwrap(), "New".into(), None)?;
        let id = enabled
            .enrollment
            .as_ref()
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .pending
            .clone();
        enabled.approve(&id)?;
        let device = enabled.claim(pending["exchange"].as_str().unwrap())?;
        access.authenticate(
            device["grant"].as_str().unwrap(),
            device["credential"].as_str().unwrap(),
        )?
    };
    assert!(runtime.guidance_scope("project")?.is_some());
    runtime.failed();
    assert!(paired.authorize().is_err());
    assert!(runtime.guidance_scope("project")?.is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn enrollment_is_single_use_and_revocation_fences_prior_admissions() -> Result<()> {
    let mut access = Access::default();
    let host = Identity {
        instance: "mac".into(),
        boot: "boot".into(),
    };
    access.enabled = Some(Enabled {
        store: crate::store::Store::open(std::path::Path::new(":memory:"))?,
        config: super::tests::scope().config,
        fingerprint: "a".repeat(64),
        enrollment: None,
        device: None,
    });
    let enabled = access.enabled()?;
    let offer = enabled.enroll(&host)?;
    let secret = offer["offer"].as_str().unwrap();
    assert!(offer.get("tailscale").is_none());
    let pending = enabled.pair(secret, "Phone".into(), None)?;
    assert!(enabled.pair(secret, "Other".into(), None).is_err());
    let exchange = pending["exchange"].as_str().unwrap();
    assert_eq!(
        failure(enabled.claim(exchange).unwrap_err()),
        Failure::Pending
    );
    assert!(enabled.approve("wrong").is_err());
    let approval = enabled
        .enrollment
        .as_ref()
        .unwrap()
        .pending
        .as_ref()
        .unwrap();
    assert_eq!(pending["comparison"], approval.comparison);
    let id = approval.pending.clone();
    enabled.approve(&id)?;
    assert!(enabled.claim(secret).is_err());
    let device = enabled.claim(exchange)?;
    assert!(enabled.claim(exchange).is_err());
    let grant = device["grant"].as_str().unwrap();
    let credential = device["credential"].as_str().unwrap();
    let scope = access.authenticate(grant, credential)?;
    assert!(access.revoke()?.is_some());
    assert!(scope.authorize().is_err());
    assert_eq!(
        failure(access.authenticate(grant, credential).err().unwrap()),
        Failure::Revoked
    );
    assert_eq!(
        failure(access.authenticate(grant, secret).err().unwrap()),
        Failure::Unauthorized
    );
    let enabled = access.enabled()?;
    let samples: Value =
        serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json"))?;
    let tunnel = &samples["routeOffer"]["tailscale"];
    enabled.config.tailscale = Some(serde_json::from_value(tunnel.clone())?);
    let next = enabled.enroll(&host)?;
    assert_eq!(&next["tailscale"], tunnel);
    let secret = next["offer"].as_str().unwrap();
    assert_eq!(
        failure(enabled.pair(secret, "Phone".into(), None).unwrap_err()),
        Failure::Invalid
    );
    enabled.enrollment.as_mut().unwrap().expires = now();
    assert_eq!(
        failure(
            enabled
                .pair(
                    secret,
                    "Phone".into(),
                    Some(serde_json::from_value(tunnel.clone())?)
                )
                .unwrap_err()
        ),
        Failure::Expired
    );
    Ok(())
}
