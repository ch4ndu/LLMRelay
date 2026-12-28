use super::network::Link;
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
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard, RwLock, RwLockReadGuard};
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
    pub(super) links: Arc<[Link]>,
}

impl Scope {
    pub fn authorize(&self) -> Result<RwLockReadGuard<'_, bool>> {
        let guard = self.active.read().map_err(|_| Failure::Blocked)?;
        ensure!(*guard, Failure::Revoked);
        // Ingress drops before the listener's failure callback can revoke the grant.
        ensure!(self.links.iter().any(Link::active), Failure::Blocked);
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
    links: Arc<[Link]>,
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
                links: self.links.clone(),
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
        let enabled = self.enabled.as_mut().context(Failure::Unauthorized)?;
        ensure!(enabled.links.iter().any(Link::active), Failure::Blocked);
        Ok(enabled)
    }

    fn revoke(&mut self) -> Option<(crate::store::Store, Scope)> {
        let enabled = self.enabled.as_mut()?;
        enabled.enrollment = None;
        let Device {
            scope, verifier, ..
        } = enabled.device.take()?;
        *scope.active.write().unwrap_or_else(|e| e.into_inner()) = false;
        self.reviews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.revoked.push_front((scope.grant.clone(), verifier));
        self.revoked.truncate(8);
        Some((enabled.store.clone(), scope))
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
    draining: Option<Arc<[Link]>>,
    cancel_restart: bool,
}

enum EndAccess<'a> {
    Revoke(&'a str),
    Disable,
    Failed(&'a Arc<[Link]>),
}

#[derive(Default)]
pub(crate) struct Runtime {
    #[cfg(test)]
    pub(super) transfers: std::sync::OnceLock<super::delivery::TransferScript>,
    control: Mutex<Control>,
    changed: Condvar,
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

    // Even on poison, fence the grant and finish cleanup before reporting failure.
    fn end_access(
        locked: LockResult<MutexGuard<'_, Access>>,
        request: EndAccess<'_>,
    ) -> Result<()> {
        let poisoned = locked.is_err();
        let mut access = locked.unwrap_or_else(|e| e.into_inner());
        match request {
            EndAccess::Revoke(grant) => {
                ensure!(
                    access
                        .enabled
                        .as_ref()
                        .context(Failure::Unauthorized)?
                        .device
                        .as_ref()
                        .is_some_and(|d| d.scope.grant == grant),
                    Failure::Replaced
                );
            }
            EndAccess::Failed(links) => {
                if !access
                    .enabled
                    .as_ref()
                    .is_some_and(|enabled| Arc::ptr_eq(&enabled.links, links))
                {
                    return Ok(());
                }
                access.error = Some(Failure::Blocked);
            }
            EndAccess::Disable => access.error = None,
        }
        let retired = access.revoke();
        if !matches!(request, EndAccess::Revoke(_)) {
            access.enabled = None;
        }
        let poisoned = poisoned || access.reviews.is_poisoned();
        // Claims hold SQLite before the grant. Release both guards before retirement.
        drop(access);
        if let Some((store, scope)) = retired {
            store.retire_phone_grant(&scope.grant)?;
            ensure!(!scope.active.is_poisoned(), Failure::Blocked);
        }
        ensure!(!poisoned, Failure::Blocked);
        Ok(())
    }

    pub(super) fn failed(&self, links: &Arc<[Link]>) -> Result<()> {
        let closed = Self::end_access(self.access.lock(), EndAccess::Failed(links));
        if closed.is_err() {
            tracing::warn!("Mobile listener closed with unsettled access state");
        }
        closed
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
                runtime.changed.notify_all();
                while control.draining.is_some() {
                    control = runtime
                        .changed
                        .wait(control)
                        .unwrap_or_else(|e| e.into_inner());
                }
                let closed = if control.listener.is_some() {
                    runtime.stop(control).map(|(_, error)| error)
                } else {
                    let error = runtime.access.lock().map(|access| access.error);
                    drop(control);
                    error.map_err(|_| Failure::Blocked.into())
                };
                let jobs = runtime.jobs.wait();
                if let Some(error) = closed? {
                    return Err(error.into());
                }
                jobs
            })
            .await,
            Ok(Ok(()))
        ) {
            tracing::error!("Mobile listener shutdown failed");
        }
    }

    // Return with Control held so no successor can appear between settlement
    // and the caller's restart decision or status snapshot.
    fn stop<'a>(
        &'a self,
        mut control: MutexGuard<'a, Control>,
    ) -> Result<(MutexGuard<'a, Control>, Option<Failure>)> {
        control.cancel_restart = false;
        let Some(listener) = control.listener.take() else {
            let closed = Self::end_access(self.access.lock(), EndAccess::Disable);
            return Ok((control, closed.err().map(failure)));
        };
        let links = listener.links.clone();
        control.draining = Some(links.clone());
        // Reserve access before releasing Control so a refresh cannot expose the old grant.
        let access = self.access.lock();
        drop(control);

        let closed = Self::end_access(access, EndAccess::Disable);
        let joined = listener.stop();
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let owned = control
            .draining
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &links));
        if owned {
            control.draining = None;
        }
        self.changed.notify_all();
        ensure!(owned, Failure::Replaced);
        ensure!(!self.control.is_poisoned(), Failure::Blocked);
        let error = closed.and(joined).err().map(failure);
        if error.is_some() {
            self.access.lock().map_err(|_| Failure::Blocked)?.error = error;
        }
        Ok((control, error))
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
        let disable = matches!(request, Admin::Disable { confirmed: true });
        let enable = matches!(
            request,
            Admin::Enable {
                confirmed: true,
                ..
            }
        );
        let mut stop_error = None;
        if control.draining.is_some() {
            if disable {
                control.cancel_restart = true;
            }
            if !matches!(request, Admin::Status {}) {
                stop_error = Some(Failure::Busy);
            }
        } else if disable
            || (enable
                && control.started
                && !app.is_draining()
                && control
                    .listener
                    .as_ref()
                    .is_none_or(|listener| !listener.links.iter().any(Link::active)))
        {
            (control, stop_error) = self.stop(control)?;
        }
        let outcome = (|| -> Result<()> {
            if let Some(error) = stop_error {
                return Err(error.into());
            }
            if disable {
                return Ok(());
            }
            ensure!(control.started && !app.is_draining(), Failure::Blocked);
            if let Admin::Enable {
                confirmed: true,
                ref config,
            } = request
            {
                ensure!(control.listener.is_none(), Failure::Busy);
                ensure!(!control.cancel_restart, Failure::Replaced);
                ensure!(
                    config.valid(&super::summary::projects(&*app.store.lock()?, None)?),
                    Failure::Invalid
                );
                // A service crash can end a pairing without running close.
                app.store.retire_prior_phone_boots(app.service_boot_id())?;
                let mut access = self.access.lock().map_err(|_| Failure::Blocked)?;
                ensure!(access.enabled.is_none(), Failure::Busy);
                ensure!(control.started && !app.is_draining(), Failure::Blocked);
                let mut config = config.clone();
                let (listener, fingerprint) = transport::listen(app, &mut config)?;
                access.enabled = Some(Enabled {
                    store: app.store.clone(),
                    links: listener.links.clone(),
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
                return Self::end_access(self.access.lock(), EndAccess::Revoke(grant));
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
        let listening = control
            .listener
            .as_ref()
            .filter(|listener| {
                access
                    .enabled
                    .as_ref()
                    .is_some_and(|enabled| Arc::ptr_eq(&enabled.links, &listener.links))
            })
            .map(transport::Listener::addresses)
            .unwrap_or_default();
        if let Some(enabled) = access.enabled.as_mut().filter(|_| !listening.is_empty()) {
            enabled.expire();
            status["enabled"] = json!(true);
            status["config"] = json!(enabled.config);
            status["listening"] = json!(listening);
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
        } else if access.enabled.is_some() {
            status["error"] = json!(Failure::Blocked);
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
            links: Arc::new([Link::fixture()]),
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
        Self::end_access(self.access.lock(), EndAccess::Revoke(grant))
    }
}

#[cfg(test)]
#[tokio::test]
async fn disable_releases_control_while_shutdown_waits_for_the_listener() -> Result<()> {
    use tokio::{task::spawn_blocking, time::timeout};

    const LIMIT: Duration = Duration::from_secs(5);
    let (root, app, ..) = crate::server::web_operation_tests::server_test_application();
    app.mobile.start();
    let device = app.mobile.pair_fixture(&app)?;
    let (listener, stopped, release) = transport::Listener::held_listener(device.links.clone());
    app.mobile.control.lock().unwrap().listener = Some(listener);
    let owner = app.clone();
    let disable = spawn_blocking(move || {
        owner
            .mobile
            .admin(&owner, json!({"kind":"disable","confirmed":true}))
    });
    let stopping = timeout(LIMIT, stopped).await;
    let (checked, observed) = tokio::sync::oneshot::channel();
    let other = app.clone();
    let probe = spawn_blocking(move || -> Result<_> {
        let runtime = &other.mobile;
        let available = runtime
            .control
            .try_lock()
            .is_ok_and(|c| c.draining.is_some());
        let status = runtime.admin(&other, json!({"kind":"status"}))?;
        let enable = runtime.admin(
            &other,
            json!({"kind":"enable","confirmed":true,"config":device.config}),
        )?;
        let revoked = device.authorize().unwrap_err();
        let mobile = runtime.clone();
        let shutdown = tokio::spawn(async move { mobile.shutdown().await });
        let (control, _) = runtime
            .changed
            .wait_timeout_while(runtime.control.lock().unwrap(), LIMIT, |c| c.started)
            .unwrap();
        let waiting = !control.started && control.draining.is_some() && !shutdown.is_finished();
        let _ = checked.send(());
        Ok((available, status, enable, revoked, waiting, shutdown))
    });
    let checked = timeout(LIMIT, observed).await;
    let held = !disable.is_finished();
    let _ = release.send(());
    let (disabled, checks) = timeout(LIMIT, async { tokio::join!(disable, probe) }).await?;
    let (available, status, enable, revoked, waiting, shutdown) = checks??;
    timeout(LIMIT, shutdown).await??;
    let disabled = disabled??;
    std::fs::remove_dir_all(root)?;
    stopping??;
    checked??;
    assert!(available && held && waiting);
    assert_eq!(revoked.downcast_ref::<Failure>(), Some(&Failure::Revoked));
    for reply in [&status, &enable, &disabled] {
        assert_eq!(reply["enabled"], false);
        assert!(reply.get("config").is_none() && reply.get("offer").is_none());
        assert!(reply.get("device").is_none() && reply.get("pending").is_none());
    }
    assert_ne!(status["error"], "BUSY");
    assert_eq!(enable["error"], "BUSY");
    assert_eq!(disabled["error"], "BLOCKED");
    let control = app.mobile.control.lock().unwrap();
    assert!(!control.started && control.listener.is_none() && control.draining.is_none());
    Ok(())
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
        links: Arc::new([Link::fixture()]),
        config: super::tests::scope().config,
        fingerprint: "a".repeat(64),
        enrollment: None,
        device: None,
    };
    let (offer, old) = {
        let mut access = runtime.access.lock().unwrap();
        access.enabled = Some(enable());
        let enabled = access.enabled()?;
        (enabled.enroll(&host)?, enabled.links.clone())
    };
    runtime.failed(&old)?;
    let paired = {
        let mut access = runtime.access.lock().unwrap();
        assert!(access.enabled.is_none() && matches!(access.error, Some(Failure::Blocked)));
        access.error = None;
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
    runtime.failed(&old)?;
    drop(paired.authorize()?);
    assert!(runtime.access.lock().unwrap().error.is_none());
    assert!(runtime.guidance_scope("project")?.is_some());
    runtime.failed(&paired.links)?;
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
        links: Arc::new([Link::fixture()]),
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
    assert!(access.revoke().is_some());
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
