//! iOS cannot send the extension SDK's multicast/broadcast queries without a managed
//! entitlement. Roon also answers the same SOOD service query via ordinary unicast.
//! Only run on a connection request, never on the room refresh timer.
use anyhow::{ensure, Result};
use futures::stream::{FuturesUnordered, StreamExt};
use if_addrs::IfAddr;
use serde::Serialize;
use std::{collections::BTreeMap, net::Ipv4Addr, ops::Range, time::Duration};
use tokio::{net::UdpSocket, time::timeout};
use uuid::Uuid;

const SERVICE: &str = "00720724-5143-4a9b-abac-0e50cba674bb";
const PORT: u16 = 9003;

#[derive(Serialize)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub host: Ipv4Addr,
    pub port: u16,
}

// Stay on-link even on small subnets. On a large LAN limit the request to the
// phone's /24 rather than sending thousands of packets on every app launch.
fn hosts(ip: Ipv4Addr, netmask: Ipv4Addr) -> Range<u32> {
    let mask = u32::from(netmask) | 0xffff_ff00;
    let ip = u32::from(ip);
    (ip & mask).saturating_add(1)..(ip | !mask)
}

fn response(packet: &[u8], host: Ipv4Addr, transaction: &str) -> Option<Server> {
    let mut data = packet.strip_prefix(b"SOOD\x02R")?;
    let (mut tid, mut service, mut id, mut name, mut port) = (None, None, None, None, None);
    while !data.is_empty() {
        let size = data[0] as usize;
        let (key, rest) = data[1..].split_at_checked(size)?;
        let size = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?) as usize;
        let (value, rest) = rest[2..].split_at_checked(size)?;
        data = rest;
        let field = match key {
            b"_tid" => &mut tid,
            b"service_id" => &mut service,
            b"unique_id" => &mut id,
            b"name" => &mut name,
            b"http_port" => &mut port,
            _ => continue,
        };
        if field.replace(std::str::from_utf8(value).ok()?).is_some() {
            return None;
        }
    }
    if tid? != transaction || service? != SERVICE {
        return None;
    }
    let id = id?.trim();
    let port = port?.parse().ok()?;
    if id.is_empty() || port == 0 {
        return None;
    }
    Some(Server {
        id: id.to_owned(),
        name: name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Roon Server")
            .to_owned(),
        host,
        port,
    })
}

async fn query(ip: Ipv4Addr, range: Range<u32>) -> Result<BTreeMap<String, Server>> {
    let mut servers = BTreeMap::new();
    let socket = UdpSocket::bind((ip, 0)).await?;
    // Unresolved neighbours can hold the entire /24's probes in the send queue.
    // Android's default buffer stalled before the last 30 hosts. The OS may cap it.
    let _ = socket2::SockRef::from(&socket).set_send_buffer_size(256 * 1024);
    let tid = Uuid::new_v4().to_string();
    let packet = format!("SOOD\x02Q\x04_tid\x00\x24{tid}\x10query_service_id\x00\x24{SERVICE}");
    let send = async {
        let mut sent = false;
        // A desktop can run the Core on the same machine.
        for target in range.clone() {
            sent |= socket
                .send_to(packet.as_bytes(), (Ipv4Addr::from(target), PORT))
                .await
                .is_ok();
            // Pace ARP resolution and leave room for the Local Network prompt.
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ensure!(
            sent,
            "In Settings, allow HiPhi DJ to access your local network. Then try again."
        );
        tokio::time::sleep(Duration::from_millis(650)).await;
        Ok(())
    };
    // Bound the sender, not the results. Even if ARP stalls the last send or
    // cuts short the reply window, keep every validated response so far.
    let send = timeout(Duration::from_secs(4), send);
    tokio::pin!(send);
    let mut buffer = [0; 2048];
    loop {
        tokio::select! {
            biased;
            done = &mut send => {
                match done {
                    Ok(result) => result?,
                    Err(_) => ensure!(!servers.is_empty(),
                        "Roon discovery timed out. Check Wi-Fi and try again, or enter the server address."),
                }
                return Ok(servers);
            }
            result = socket.recv_from(&mut buffer) => {
                let (len, from) = result?;
                let std::net::SocketAddr::V4(from) = from else { continue };
                let host = *from.ip();
                if from.port() != PORT || !range.contains(&u32::from(host)) {
                    continue;
                }
                if let Some(server) = response(&buffer[..len], host, &tid) {
                    servers.entry(server.id.clone()).or_insert(server);
                }
            }
        }
    }
}

fn is_lan_interface(name: &str, ios: bool) -> bool {
    // Only on iOS: en* covers Wi-Fi and Ethernet, not cellular, VPNs or peer links.
    !ios || name.starts_with("en")
}

pub async fn discover() -> Result<Vec<Server>> {
    let mut scans = FuturesUnordered::new();
    for interface in if_addrs::get_if_addrs()? {
        if !interface.is_oper_up()
            || interface.is_p2p()
            || !is_lan_interface(&interface.name, cfg!(target_os = "ios"))
        {
            continue;
        }
        let IfAddr::V4(addr) = interface.addr else {
            continue;
        };
        if addr.ip.is_private() {
            let range = hosts(addr.ip, addr.netmask);
            if !range.is_empty() {
                scans.push(query(addr.ip, range));
            }
        }
    }
    ensure!(
        !scans.is_empty(),
        "Join the same local network as your Roon Server or enter its address manually."
    );
    // A host can have Wi-Fi, Ethernet and virtual interfaces simultaneously.
    // One failed interface or a reply from another Core must not hide the selected one.
    let mut servers = BTreeMap::new();
    let mut succeeded = false;
    let mut first_error = None;
    while let Some(scan) = scans.next().await {
        match scan {
            Ok(found) => {
                succeeded = true;
                for (id, server) in found {
                    servers.entry(id).or_insert(server);
                }
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if !succeeded {
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(servers.into_values().collect())
}

pub(super) fn select<'a>(servers: &'a [Server], id: &str) -> Result<&'a Server> {
    match servers {
        [server] if id.is_empty() => Ok(server),
        [] => anyhow::bail!("No Roon Server found. Check Wi-Fi and Local Network access, then try again."),
        _ if id.is_empty() => anyhow::bail!("Choose a Roon Server in Local network settings."),
        _ => servers.iter().find(|s| s.id == id).ok_or_else(|| {
            anyhow::anyhow!("Your Roon Server is unavailable. Check Wi-Fi or choose a server in Local network settings.")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnects_only_to_the_selected_server_after_an_address_change() {
        let servers = ["other", "saved"].map(|id| Server {
            id: id.into(),
            name: "Home".into(),
            host: Ipv4Addr::LOCALHOST,
            port: 9331,
        });
        assert!(select(&servers, "").is_err());
        assert!(select(&servers[..1], "saved").is_err());
        assert!(select(&[], "saved").is_err());
        assert_eq!(select(&servers, "saved").unwrap().id, "saved");
        assert_eq!(select(&servers[..1], "").unwrap().id, "other");
    }

    #[test]
    fn android_wifi_and_linux_ethernet_are_not_subject_to_the_ios_interface_filter() {
        assert!(is_lan_interface("en0", true));
        assert!(!is_lan_interface("awdl0", true));
        assert!(is_lan_interface("wlan0", false));
        assert!(is_lan_interface("eth0", false));
    }

    #[test]
    fn respects_smaller_subnets_and_bounds_large_networks() {
        let ip = Ipv4Addr::new(192, 168, 4, 135);
        let last = |mask| hosts(ip, mask).map(|ip| ip & 255).collect::<Vec<_>>();
        assert_eq!(
            last([255, 255, 255, 240].into()),
            (129..143).collect::<Vec<_>>()
        );
        assert_eq!(last([255, 255, 0, 0].into()), (1..255).collect::<Vec<_>>());
        assert!(hosts(ip, Ipv4Addr::BROADCAST).is_empty());
    }

    #[test]
    fn uses_the_advertised_port_and_rejects_foreign_or_truncated_replies() {
        let ip = Ipv4Addr::new(192, 168, 1, 33);
        let packet = format!("SOOD\x02R\x04_tid\x00\x03abc\x0aservice_id\x00\x24{SERVICE}\x09unique_id\x00\x04core\x04name\x00\x05Study\x09http_port\x00\x049331");
        let parsed = response(packet.as_bytes(), ip, "abc").unwrap();
        assert_eq!(
            (&*parsed.id, &*parsed.name, parsed.host, parsed.port),
            ("core", "Study", ip, 9331)
        );
        assert!(response(packet.as_bytes(), ip, "xyz").is_none());
        assert!(response(
            packet.replace(SERVICE, &"x".repeat(36)).as_bytes(),
            ip,
            "abc"
        )
        .is_none());
        assert!(response(packet.replace("9331", "0000").as_bytes(), ip, "abc").is_none());
        for end in 0..packet.len() {
            assert!(response(&packet.as_bytes()[..end], ip, "abc").is_none());
        }
    }
}
