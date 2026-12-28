use super::access::Config;
use super::transport::Failure;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::net::{TcpListener, TcpSocket, TcpStream};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Tunnel {
    interface: String,
    pub address: Ipv4Addr,
    phone: Ipv4Addr,
}

pub(super) fn non_null_tunnel<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Tunnel>, D::Error> {
    Tunnel::deserialize(input).map(Some)
}

fn tail_address(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

impl Tunnel {
    pub fn valid(&self) -> bool {
        numbered(&self.interface, "utun")
            && tail_address(self.address)
            && tail_address(self.phone)
            && self.address != self.phone
    }
}

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct Interface {
    interface: String,
    address: Ipv4Addr,
    #[serde(skip)]
    mask: u32,
    #[serde(skip)]
    index: u32,
}

impl Interface {
    fn permits(&self, peer: Ipv4Addr, local: &[Ipv4Addr]) -> bool {
        let host = u32::from(peer) & !self.mask;
        peer.is_private()
            && !local.contains(&peer)
            && u32::from(peer) & self.mask == u32::from(self.address) & self.mask
            && host != 0
            && host != !self.mask
    }
}

pub(super) struct Inventory {
    pub lan: Vec<Interface>,
    pub tunnels: Vec<Interface>,
    local: Vec<Ipv4Addr>,
}

pub(super) fn inventory() -> Result<Inventory> {
    let mut links = Inventory {
        lan: vec![],
        tunnels: vec![],
        local: vec![],
    };
    let mut first = std::ptr::null_mut();
    // Copy IPv4 entries while the list is owned, including excluded local addresses.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut cursor = first;
        while let Some(entry) = cursor.as_ref() {
            cursor = entry.ifa_next;
            if entry.ifa_addr.is_null() || (*entry.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let ip = |ptr: *const libc::sockaddr| {
                Ipv4Addr::from(
                    (*ptr.cast::<libc::sockaddr_in>())
                        .sin_addr
                        .s_addr
                        .to_ne_bytes(),
                )
            };
            let address = ip(entry.ifa_addr);
            links.local.push(address);
            let flags = entry.ifa_flags as i32;
            let required = libc::IFF_UP | libc::IFF_RUNNING;
            if flags & required != required
                || flags & libc::IFF_LOOPBACK != 0
                || entry.ifa_name.is_null()
            {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy();
            let index = libc::if_nametoindex(entry.ifa_name);
            if index == 0 {
                continue;
            }
            if tail_address(address)
                && numbered(&name, "utun")
                && flags & libc::IFF_POINTOPOINT != 0
            {
                links.tunnels.push(Interface {
                    interface: name.into_owned(),
                    address,
                    mask: 0,
                    index,
                });
                continue;
            }
            if !address.is_private()
                || !numbered(&name, "en")
                || flags & libc::IFF_BROADCAST == 0
                || flags & libc::IFF_POINTOPOINT != 0
                || entry.ifa_netmask.is_null()
            {
                continue;
            }
            let mask = u32::from(ip(entry.ifa_netmask));
            let prefix = mask.leading_ones();
            if (8..=30).contains(&prefix) && mask.count_ones() == prefix {
                links.lan.push(Interface {
                    interface: name.into_owned(),
                    address,
                    mask,
                    index,
                });
            }
        }
        libc::freeifaddrs(first);
    }
    Ok(links)
}

// Connect an unbound datagram socket to select a source without a wildcard
// listener or a packet. Binding the source first would hide a wrong route.
fn selected_source(phone: Ipv4Addr) -> std::io::Result<IpAddr> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // The successful socket call transfers sole ownership of this descriptor.
    let socket = unsafe { UdpSocket::from_raw_fd(fd) };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    socket.connect((phone, 9))?;
    Ok(socket.local_addr()?.ip())
}

#[derive(Clone)]
pub(super) struct Link {
    interface: Interface,
    phone: Option<Ipv4Addr>,
    active: Arc<AtomicBool>,
}

impl Link {
    #[cfg(test)]
    pub(super) fn fixture() -> Self {
        Self {
            interface: Interface {
                interface: "en0".into(),
                address: Ipv4Addr::new(192, 168, 1, 10),
                mask: 0xffffff00,
                index: 1,
            },
            phone: None,
            active: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn address(&self) -> Ipv4Addr {
        self.interface.address
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn current(&self, peer: Option<Ipv4Addr>) -> bool {
        self.active() && inventory().is_ok_and(|links| self.permits(&links, peer, selected_source))
    }

    fn permits(
        &self,
        links: &Inventory,
        peer: Option<Ipv4Addr>,
        source: impl FnOnce(Ipv4Addr) -> std::io::Result<IpAddr>,
    ) -> bool {
        match self.phone {
            None => {
                links.lan.contains(&self.interface)
                    && peer.is_none_or(|ip| self.interface.permits(ip, &links.local))
            }
            Some(phone) => {
                links.tunnels.contains(&self.interface)
                    && links
                        .local
                        .iter()
                        .filter(|ip| **ip == self.address())
                        .count()
                        == 1
                    && !links.local.contains(&phone)
                    && peer.is_none_or(|ip| ip == phone)
                    && source(phone).is_ok_and(|ip| ip == self.address())
            }
        }
    }
}

pub(super) struct Ingress {
    listener: TcpListener,
    pub link: Link,
}

impl Ingress {
    fn bind(interface: &Interface, phone: Option<Ipv4Addr>, port: u16) -> Result<Self> {
        let link = Link {
            interface: interface.clone(),
            phone,
            active: Arc::new(AtomicBool::new(true)),
        };
        ensure!(link.current(None), Failure::Blocked);
        let socket = TcpSocket::new_v4()?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // Bind ingress to the selected link, even on multihomed Macs.
            let result = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::IPPROTO_IP,
                    libc::IP_BOUND_IF,
                    std::ptr::from_ref(&interface.index).cast(),
                    std::mem::size_of::<u32>() as libc::socklen_t,
                )
            };
            if result != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        ensure!(cfg!(target_os = "macos"), Failure::Unsupported);
        socket.bind(SocketAddr::from((interface.address, port)))?;
        Ok(Self {
            listener: socket.listen(8)?,
            link,
        })
    }
}

pub(super) async fn accept(
    listeners: &[Ingress],
) -> (usize, std::io::Result<(TcpStream, SocketAddr)>) {
    use std::task::Poll;
    std::future::poll_fn(|cx| {
        for (index, ingress) in listeners.iter().enumerate() {
            if let Poll::Ready(result) = ingress.listener.poll_accept(cx) {
                return Poll::Ready((index, result));
            }
        }
        Poll::Pending
    })
    .await
}

impl Drop for Ingress {
    fn drop(&mut self) {
        self.link.active.store(false, Ordering::Release);
    }
}

pub(super) fn open(config: &Config) -> Result<Vec<Ingress>> {
    let links = inventory()?;
    let mut listeners = Vec::new();
    let lan = links
        .lan
        .iter()
        .find(|i| i.address == config.address && i.interface == config.interface)
        .context(Failure::Blocked)?;
    if let Ok(listener) = Ingress::bind(lan, None, config.port) {
        listeners.push(listener);
    }
    if let Some(route) = &config.tailscale {
        ensure!(route.valid(), Failure::Invalid);
        if let Some(interface) = links
            .tunnels
            .iter()
            .find(|i| i.address == route.address && i.interface == route.interface)
        {
            if let Ok(listener) = Ingress::bind(interface, Some(route.phone), config.port) {
                listeners.push(listener);
            }
        }
    }
    ensure!(!listeners.is_empty(), Failure::Blocked);
    Ok(listeners)
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
