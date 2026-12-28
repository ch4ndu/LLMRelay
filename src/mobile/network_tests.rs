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
fn loss_of_lan_does_not_restore_a_removed_listener_or_drop_a_valid_tunnel() {
    let lan = Link::fixture();
    let tunnel = Link {
        interface: Interface {
            interface: "utun1".into(),
            address: Ipv4Addr::new(100, 64, 1, 2),
            mask: 0,
            index: 7,
        },
        phone: Some(Ipv4Addr::new(100, 64, 1, 3)),
        active: Arc::new(AtomicBool::new(true)),
    };
    let mut links = Inventory {
        lan: vec![lan.interface.clone()],
        tunnels: vec![tunnel.interface.clone()],
        local: vec![lan.address(), tunnel.address()],
    };
    let permitted = |link: &Link, inventory: &Inventory| {
        link.active() && link.permits(inventory, None, |_| Ok(tunnel.address().into()))
    };
    let mut device = crate::mobile::tests::scope();
    device.links = Arc::new([lan.clone(), tunnel.clone()]);
    let retained = device.clone();
    assert!(permitted(&lan, &links) && permitted(&tunnel, &links));
    links.lan.clear();
    assert!(!permitted(&lan, &links));
    assert!(permitted(&tunnel, &links));
    // Dropping an ingress on either link or accept failure clears its active bit.
    lan.active.store(false, Ordering::Release);
    links.lan.push(lan.interface.clone());
    assert!(!permitted(&lan, &links));
    assert!(permitted(&tunnel, &links));
    drop(retained.authorize().unwrap());

    tunnel.active.store(false, Ordering::Release);
    assert!(!permitted(&tunnel, &links));
    // The last ingress has dropped, but the failure callback has yet to retire the grant.
    let error = retained.authorize().unwrap_err();
    assert_eq!(error.downcast_ref::<Failure>(), Some(&Failure::Blocked));

    *device.active.write().unwrap() = false;
    let error = retained.authorize().unwrap_err();
    assert_eq!(error.downcast_ref::<Failure>(), Some(&Failure::Revoked));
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
