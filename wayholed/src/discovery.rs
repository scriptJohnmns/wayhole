use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use wayhole_core::{MDNS_SERVICE_TYPE, PROTOCOL_VERSION};

#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    PeerFound {
        peer_id: String,
        hostname: String,
        addresses: Vec<String>,
        short_fp: Option<String>,
    },
    PeerLost {
        fullname: String,
    },
}

pub struct MdnsHandle {
    daemon: ServiceDaemon,
    fullname: String,
}

impl MdnsHandle {
    pub fn shutdown(self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// Inicia anúncio mDNS (`_wayhole._udp.local.`) e descoberta automática de peers na LAN.
pub fn start_mdns(
    local_device_id: String,
    hostname: String,
    listen_port: u16,
    local_short_code: String,
) -> Result<(MdnsHandle, mpsc::UnboundedReceiver<DiscoveryEvent>)> {
    let daemon = ServiceDaemon::new()?;
    let instance_name = format!(
        "{}-{}",
        sanitize_instance_name(&hostname),
        &local_device_id[..8.min(local_device_id.len())]
    );
    let host_label = format!("{}.local.", sanitize_instance_name(&hostname));

    let mut properties = HashMap::new();
    properties.insert("id".to_string(), local_device_id.clone());
    properties.insert("host".to_string(), hostname.clone());
    properties.insert("fp".to_string(), local_short_code);
    properties.insert("ver".to_string(), PROTOCOL_VERSION.to_string());

    let service_info = ServiceInfo::new(
        MDNS_SERVICE_TYPE,
        &instance_name,
        &host_label,
        "",
        listen_port,
        Some(properties),
    )?
    .enable_addr_auto();

    let fullname = service_info.get_fullname().to_string();
    daemon.register(service_info)?;
    info!(
        "mDNS anunciado em {} (instância: {}, porta: {})",
        MDNS_SERVICE_TYPE, instance_name, listen_port
    );

    let receiver = daemon.browse(MDNS_SERVICE_TYPE)?;
    let (tx, rx) = mpsc::unbounded_channel();

    tokio::task::spawn_blocking(move || {
        while let Ok(event) = receiver.recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let props = info.get_properties();
                    let Some(peer_id) = props.get_property_val_str("id") else {
                        continue;
                    };
                    if peer_id == local_device_id {
                        continue;
                    }
                    let peer_host = props
                        .get_property_val_str("host")
                        .unwrap_or_else(|| info.get_hostname().trim_end_matches(".local."))
                        .to_string();
                    let short_fp = props.get_property_val_str("fp").map(|s| s.to_string());
                    let port = info.get_port();

                    let mut addresses: Vec<String> = info
                        .get_addresses()
                        .iter()
                        .map(|ip| match ip {
                            std::net::IpAddr::V4(v4) => format!("{v4}:{port}"),
                            std::net::IpAddr::V6(v6) => format!("[{v6}]:{port}"),
                        })
                        .collect();
                    // Prioriza IPv4 na ordenação para conexões LAN mais previsíveis.
                    addresses.sort_by_key(|a| a.starts_with('['));

                    if addresses.is_empty() {
                        continue;
                    }
                    debug!(
                        "mDNS peer descoberto: {} ({}) em {:?}",
                        peer_host, peer_id, addresses
                    );
                    if tx
                        .send(DiscoveryEvent::PeerFound {
                            peer_id: peer_id.to_string(),
                            hostname: peer_host,
                            addresses,
                            short_fp,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                ServiceEvent::ServiceRemoved(_ty, fullname) => {
                    if tx.send(DiscoveryEvent::PeerLost { fullname }).is_err() {
                        break;
                    }
                }
                ServiceEvent::SearchStarted(_) | ServiceEvent::SearchStopped(_) => {}
                other => {
                    debug!("mDNS evento: {:?}", other);
                }
            }
        }
        warn!("loop mDNS encerrado");
    });

    Ok((MdnsHandle { daemon, fullname }, rx))
}

fn sanitize_instance_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "wayhole".to_string()
    } else {
        cleaned
    }
}
