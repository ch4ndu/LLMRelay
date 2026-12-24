use super::*;

#[test]
fn peer_must_be_a_distinct_host_on_the_selected_link() {
    let link = Interface {
        interface: "en0".into(),
        address: Ipv4Addr::new(192, 168, 1, 10),
        mask: 0xffffff00,
        index: 1,
    };
    let local = [link.address, Ipv4Addr::new(192, 168, 1, 12)];
    assert!(link.permits(Ipv4Addr::new(192, 168, 1, 11), &local));
    for peer in [
        local[0],
        local[1],
        Ipv4Addr::new(100, 64, 1, 2),
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::new(192, 168, 2, 11),
        Ipv4Addr::new(192, 168, 1, 255),
        Ipv4Addr::new(192, 168, 1, 0),
    ] {
        assert!(!link.permits(peer, &local));
    }
}

#[test]
fn tunnel_requires_the_selected_phone_interface_and_kernel_source() {
    let mac = Ipv4Addr::new(100, 64, 1, 2);
    let phone = Ipv4Addr::new(100, 99, 2, 3);
    let other = Ipv4Addr::new(100, 99, 2, 4);
    let link = Link {
        interface: Interface {
            interface: "utun4".into(),
            address: mac,
            mask: 0,
            index: 7,
        },
        phone: Some(phone),
        active: Arc::new(AtomicBool::new(true)),
    };
    let mut links = Inventory {
        lan: vec![],
        tunnels: vec![link.interface.clone()],
        local: vec![mac],
    };
    let source = |target| {
        assert_eq!(target, phone);
        Ok(mac.into())
    };
    assert!(link.permits(&links, None, source));
    assert!(link.permits(&links, Some(phone), source));
    assert!(!link.permits(&links, Some(other), source));
    assert!(!link.permits(&links, Some(phone), |_| Ok(other.into())));
    links.tunnels[0].index += 1;
    assert!(!link.permits(&links, Some(phone), source));
    links.tunnels[0].index -= 1;
    links.local.push(phone);
    assert!(!link.permits(&links, Some(phone), source));
}

#[test]
fn tunnel_configuration_rejects_lan_public_and_self() {
    let mut tunnel = Tunnel {
        interface: "utun4".into(),
        address: Ipv4Addr::new(100, 64, 1, 2),
        phone: Ipv4Addr::new(100, 127, 2, 3),
    };
    assert!(tunnel.valid());
    tunnel.interface = "en0".into();
    assert!(!tunnel.valid());
    tunnel.interface = "utun4".into();
    for invalid in [
        tunnel.address,
        Ipv4Addr::new(192, 168, 1, 10),
        Ipv4Addr::new(100, 128, 1, 2),
    ] {
        tunnel.phone = invalid;
        assert!(!tunnel.valid());
    }
}
