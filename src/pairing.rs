//! `--pair`: shows a QR code that connects the phone app to this server.
//!
//! The code contains the API key, so nothing here may log. It only reads the
//! config file: no port, database or running server is touched.
//! The link format is shared with the phone app, see docs/pairing.md.

use crate::config::{AppConfig, ServerConfig, validate_host};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use qrcode::{EcLevel, QrCode, render::unicode::Dense1x2};
use std::io::Write;
use std::net::IpAddr;
use std::path::PathBuf;

#[derive(Debug, Default, clap::Args)]
pub struct PairOptions {
    #[arg(
        long,
        requires = "pair",
        help = "With --pair: connect over the local network, without encryption"
    )]
    local: bool,

    #[arg(
        long,
        requires = "pair",
        value_name = "HOST",
        help = "With --pair: use this address instead of [server].public_host"
    )]
    host: Option<String>,

    #[arg(
        long,
        requires = "pair",
        value_name = "PORT",
        value_parser = clap::value_parser!(u16).range(1..),
        help = "With --pair: use this port instead of [server].public_port"
    )]
    port: Option<u16>,

    #[arg(
        long,
        requires = "pair",
        conflicts_with = "local",
        value_name = "true|false",
        help = "With --pair: use this instead of [server].public_tls"
    )]
    tls: Option<bool>,

    #[arg(
        long,
        requires = "pair",
        help = "With --pair: also print the API key and the link as text"
    )]
    show_key: bool,
}

/// Where the phone connects to.
#[derive(Debug, PartialEq)]
struct Address {
    host: String,
    port: u16,
    tls: bool,
}

pub fn run(config_path: Option<PathBuf>, options: &PairOptions) -> Result<(), String> {
    let path = config_path.unwrap_or_else(AppConfig::config_file_path);
    let config = AppConfig::load_from_path(Some(&path)).map_err(|e| {
        // The following lines of a syntax error quote the file, maybe a key.
        let error = e.to_string();
        let reason = error.lines().next().unwrap_or_default();
        format!("Can't read {}: {reason}", path.display())
    })?;
    let interfaces = if options.local {
        lan_interfaces().map_err(|e| format!("Can't list the network interfaces: {e}"))?
    } else {
        Vec::new()
    };
    let screen = pairing_screen(&config.server, options, &interfaces)
        .map_err(|e| format!("{e}\n\nConfig file: {}", path.display()))?;
    std::io::stdout()
        .write_all(screen.as_bytes())
        .map_err(|e| format!("Can't print the code: {e}"))
}

fn pairing_screen(
    server: &ServerConfig,
    options: &PairOptions,
    interfaces: &[(String, IpAddr)],
) -> Result<String, String> {
    server
        .check_api_key()
        .map_err(|e| format!("Refusing to pair: {e}"))?;
    let address = if options.local {
        local_address(server, options, interfaces)?
    } else {
        public_address(server, options)?
    };
    let link = pairing_link(&address, &server.api_key);
    let (code, columns, rows) = qr_code(&link)?;

    let Address { host, port, tls } = &address;
    let shown_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let encryption = if *tls { "encrypted" } else { "NOT ENCRYPTED" };
    let mut out = format!(
        "Scan this code with the Luna AI app on your phone.\n\
         Address: {shown_host}, port {port}, {encryption}\n\n\
         {code}\n\
         WARNING: this code contains your API key and gives full access to Luna.\n\
         Do not photograph or share it. Clear the terminal when you are done.\n"
    );
    if !tls {
        out.push_str(
            "WARNING: without encryption, the key and your chats can be read by others on\n\
             the network. Use this only on a network you trust.\n",
        );
    }
    if is_loopback(host) {
        out.push_str("Note: this address only works on this computer, not on a phone.\n");
    }
    out.push_str(&format!(
        "\nCode cut off or broken? It needs a window of {columns} columns and {rows} rows: make\n\
         the window larger or the font smaller (often Ctrl and -), and run this again.\n"
    ));
    if options.show_key {
        out.push_str(&format!("\nAPI key: {}\nLink: {link}\n", server.api_key));
    }
    Ok(out)
}

fn public_address(server: &ServerConfig, options: &PairOptions) -> Result<Address, String> {
    let host = match &options.host {
        Some(host) => checked_host(host)?,
        None => server
            .public_host()?
            .ok_or(
                "Luna doesn't know the address your phone can reach this server at.\n\n\
                 If it has a public address with HTTPS (reverse proxy or tunnel), add it to\n\
                 the [server] section of the config file:\n\n\
                 \x20 public_host = \"luna.example.com\"\n\
                 \x20 public_port = 443      # default\n\
                 \x20 public_tls = true      # default\n\n\
                 and run --pair again; the server needs no restart for this. For one time only:\n\
                 --pair --host luna.example.com\n\n\
                 If the phone is on the same network, use --pair --local. The key and chats\n\
                 then travel unencrypted.",
            )?
            .to_string(),
    };
    let port = options.port.unwrap_or(server.public_port);
    if port == 0 {
        return Err("[server].public_port must be between 1 and 65535.".into());
    }
    Ok(Address {
        host,
        port,
        tls: options.tls.unwrap_or(server.public_tls),
    })
}

fn local_address(
    server: &ServerConfig,
    options: &PairOptions,
    interfaces: &[(String, IpAddr)],
) -> Result<Address, String> {
    let bind = server.host.trim().trim_matches(['[', ']']);
    if is_loopback(bind) {
        return Err(format!(
            "The server only accepts connections from this computer ([server].host is\n\
             \"{bind}\"), so a phone can't reach it over the local network.\n\n\
             Set host = \"0.0.0.0\" in the [server] section, restart the server and run this\n\
             again. Everyone on the network can then reach it, protected by the API key only.\n\
             If you have a reverse proxy or tunnel, set public_host instead and use --pair."
        ));
    }
    let bind_ip = bind.parse::<IpAddr>().ok();
    let host = match (&options.host, bind_ip) {
        (Some(host), _) => checked_host(host)?,
        (None, None) => {
            validate_host(bind).map_err(|e| format!("[server].host {e}"))?;
            bind.to_string()
        }
        (None, Some(bind_ip)) => choose_interface(bind_ip, interfaces)?.to_string(),
    };
    Ok(Address {
        host,
        port: options.port.unwrap_or(server.port),
        tls: false,
    })
}

/// The one LAN address the server listens on. IPv6 only counts without IPv4.
fn choose_interface(bind: IpAddr, interfaces: &[(String, IpAddr)]) -> Result<IpAddr, String> {
    let mut found: Vec<&(String, IpAddr)> = interfaces
        .iter()
        .filter(|(_, ip)| match bind {
            IpAddr::V4(b) if b.is_unspecified() => ip.is_ipv4(),
            IpAddr::V6(b) if b.is_unspecified() => true,
            _ => *ip == bind,
        })
        .collect();
    if found.iter().any(|(_, ip)| ip.is_ipv4()) {
        found.retain(|(_, ip)| ip.is_ipv4());
    }
    match found.as_slice() {
        [(_, ip)] => Ok(*ip),
        [] => Err(
            "Found no local network address the server listens on. If you know the address,\n\
             use --pair --local --host ADDRESS."
                .into(),
        ),
        many => {
            let list: String = many
                .iter()
                .map(|(name, ip)| format!("\n  --pair --local --host {ip}    ({name})"))
                .collect();
            Err(format!(
                "This computer has several local addresses. Pick the one on your phone's network:\n{list}"
            ))
        }
    }
}

/// Private addresses of this computer, without containers, VMs and VPNs.
fn lan_interfaces() -> std::io::Result<Vec<(String, IpAddr)>> {
    Ok(if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|i| i.is_oper_up() && is_lan(&i.name, i.ip()))
        .map(|i| (i.name.clone(), i.ip()))
        .collect())
}

fn is_lan(interface: &str, ip: IpAddr) -> bool {
    const VIRTUAL: [&str; 18] = [
        "docker",
        "br-",
        "veth",
        "virbr",
        "vmnet",
        "vboxnet",
        "lxc",
        "lxd",
        "incus",
        "podman",
        "cni",
        "flannel",
        "cali",
        "tun",
        "tap",
        "wg",
        "zt",
        "tailscale",
    ];
    let private = match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.is_unique_local(),
    };
    private && !VIRTUAL.iter().any(|prefix| interface.starts_with(prefix))
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn checked_host(host: &str) -> Result<String, String> {
    validate_host(host).map_err(|e| format!("--host {e}"))?;
    Ok(host.to_string())
}

fn pairing_link(address: &Address, key: &str) -> String {
    const ENCODED: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    format!(
        "luna://pair?v=1&host={}&port={}&tls={}&key={}",
        utf8_percent_encode(&address.host, ENCODED),
        address.port,
        u8::from(address.tls),
        utf8_percent_encode(key, ENCODED),
    )
}

/// The code as terminal text, with its size in columns and rows.
///
/// Two modules per character, and the lowest error correction, to keep it
/// small. Black on white is set explicitly (from the fixed part of the
/// 256-colour palette), so it doesn't depend on the terminal's theme.
fn qr_code(link: &str) -> Result<(String, usize, usize), String> {
    let code = QrCode::with_error_correction_level(link, EcLevel::L)
        .map_err(|_| "The API key is too long for a QR code.".to_string())?;
    let blocks = code.render::<Dense1x2>().quiet_zone(true).build();
    let columns = blocks.lines().next().map_or(0, |l| l.chars().count());
    let rows = blocks.lines().count();
    let text = blocks
        .lines()
        .map(|line| format!("\x1b[38;5;16;48;5;231m{line}\x1b[0m\n"))
        .collect();
    Ok((text, columns, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "fake-key-0123456789-0123456789-0123456789";

    fn server(host: &str) -> ServerConfig {
        ServerConfig {
            host: host.into(),
            api_key: KEY.into(),
            ..Default::default()
        }
    }

    fn public_server() -> ServerConfig {
        ServerConfig {
            public_host: Some("luna.example.com".into()),
            ..server("127.0.0.1")
        }
    }

    fn local() -> PairOptions {
        PairOptions {
            local: true,
            ..Default::default()
        }
    }

    fn lan(list: &[(&str, &str)]) -> Vec<(String, IpAddr)> {
        list.iter()
            .map(|(name, ip)| (name.to_string(), ip.parse().unwrap()))
            .collect()
    }

    /// Reads the code off the printed screen, as a camera would.
    fn scan(screen: &str) -> String {
        const SCALE: usize = 4;
        let mut modules: Vec<Vec<bool>> = Vec::new();
        for line in screen.lines() {
            let Some(line) = line.strip_prefix("\x1b[38;5;16;48;5;231m") else {
                continue;
            };
            let line = line.strip_suffix("\x1b[0m").unwrap();
            modules.push(line.chars().map(|c| "█▀".contains(c)).collect());
            modules.push(line.chars().map(|c| "█▄".contains(c)).collect());
        }
        let (w, h) = (modules[0].len() * SCALE, modules.len() * SCALE);
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
            if modules[y / SCALE][x / SCALE] {
                0
            } else {
                255
            }
        });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        grids[0].decode().unwrap().1
    }

    #[test]
    fn link_encodes_every_value() {
        let address = Address {
            host: "2001:db8::1".into(),
            port: 8443,
            tls: false,
        };
        assert_eq!(
            pairing_link(&address, "a+b/c=&?#% ~-._é"),
            "luna://pair?v=1&host=2001%3Adb8%3A%3A1&port=8443&tls=0\
             &key=a%2Bb%2Fc%3D%26%3F%23%25%20~-._%C3%A9"
        );
    }

    #[test]
    fn defaults_are_written_out_and_the_code_scans() {
        let screen = pairing_screen(&public_server(), &PairOptions::default(), &[]).unwrap();
        assert_eq!(
            scan(&screen),
            format!("luna://pair?v=1&host=luna.example.com&port=443&tls=1&key={KEY}")
        );
        assert!(screen.contains("Address: luna.example.com, port 443, encrypted"));
        assert!(!screen.contains("without encryption"));
    }

    #[test]
    fn special_characters_survive_the_code() {
        let mut server = public_server();
        server.api_key = "p+/=&?#% \"é漢 0123456789 0123456789 0123".into();
        let link = scan(&pairing_screen(&server, &PairOptions::default(), &[]).unwrap());
        let url = url::Url::parse(&link).unwrap();
        let key = url.query_pairs().find(|(name, _)| name == "key").unwrap().1;
        assert_eq!(key, server.api_key);
    }

    #[test]
    fn key_is_text_only_when_asked() {
        let mut options = PairOptions::default();
        let screen = pairing_screen(&public_server(), &options, &[]).unwrap();
        assert!(!screen.contains(KEY) && !screen.contains("luna://"));
        assert!(screen.contains("full access"));

        options.show_key = true;
        let screen = pairing_screen(&public_server(), &options, &[]).unwrap();
        assert!(screen.contains(&format!("API key: {KEY}\nLink: luna://pair?v=1&host=")));
    }

    #[test]
    fn screen_fits_80_columns() {
        let mut server = public_server();
        server.api_key = "f".repeat(64);
        let options = PairOptions {
            tls: Some(false),
            ..Default::default()
        };
        for line in pairing_screen(&server, &options, &[]).unwrap().lines() {
            let line = line
                .trim_start_matches("\x1b[38;5;16;48;5;231m")
                .trim_end_matches("\x1b[0m");
            assert!(line.chars().count() <= 80, "{line}");
        }
    }

    #[test]
    fn command_line_overrides_the_config() {
        let options = PairOptions {
            host: Some("192.0.2.7".into()),
            port: Some(8443),
            tls: Some(false),
            ..Default::default()
        };
        let mut server = public_server();
        let expected = Address {
            host: "192.0.2.7".into(),
            port: 8443,
            tls: false,
        };
        assert_eq!(public_address(&server, &options), Ok(expected));
        // Also when the config is no good.
        server.public_host = Some("https://x".into());
        assert!(public_address(&server, &options).is_ok());

        let options = PairOptions {
            host: Some("https://x".into()),
            ..Default::default()
        };
        let err = public_address(&server, &options).unwrap_err();
        assert!(err.starts_with("--host must not include a scheme"), "{err}");
    }

    #[test]
    fn missing_or_bad_public_address_is_explained() {
        let mut server = server("0.0.0.0");
        let options = PairOptions::default();
        let err = pairing_screen(&server, &options, &[]).unwrap_err();
        assert!(err.contains("public_host =") && err.contains("--local"));

        server.public_host = Some("https://x".into());
        let err = pairing_screen(&server, &options, &[]).unwrap_err();
        assert!(err.starts_with("[server].public_host must not"), "{err}");

        server.public_host = Some("x.example".into());
        server.public_port = 0;
        let err = pairing_screen(&server, &options, &[]).unwrap_err();
        assert!(err.contains("public_port"), "{err}");
    }

    #[test]
    fn weak_keys_are_refused() {
        for key in ["", "LUna", "short-key"] {
            let mut server = public_server();
            server.api_key = key.into();
            let err = pairing_screen(&server, &PairOptions::default(), &[]).unwrap_err();
            assert!(err.starts_with("Refusing to pair: "), "{err}");
            assert!(!err.contains("short-key"));
        }
    }

    #[test]
    fn local_uses_the_lan_address_and_real_port() {
        let one = lan(&[("eth0", "192.168.1.5"), ("eth0", "fd00::5")]);
        for bind in ["0.0.0.0", "::", "[::]", "192.168.1.5"] {
            let address = local_address(&server(bind), &local(), &one).unwrap();
            assert_eq!(address.host, "192.168.1.5", "{bind}");
            assert_eq!((address.port, address.tls), (8080, false));
        }
        let screen = pairing_screen(&server("0.0.0.0"), &local(), &one).unwrap();
        assert!(screen.contains("port 8080, NOT ENCRYPTED"));
        assert!(screen.contains("without encryption, the key"));
    }

    #[test]
    fn local_needs_a_choice_between_several_addresses() {
        let two = lan(&[("eth0", "192.168.1.5"), ("wlan0", "10.0.0.8")]);
        let err = local_address(&server("0.0.0.0"), &local(), &two).unwrap_err();
        assert!(err.contains("192.168.1.5    (eth0)") && err.contains("10.0.0.8    (wlan0)"));

        // Listening on one of them, or choosing one, settles it.
        let address = local_address(&server("10.0.0.8"), &local(), &two).unwrap();
        assert_eq!(address.host, "10.0.0.8");
        let options = PairOptions {
            host: Some("192.168.1.5".into()),
            ..local()
        };
        let address = local_address(&server("0.0.0.0"), &options, &two).unwrap();
        assert_eq!(address.host, "192.168.1.5");
    }

    #[test]
    fn local_without_a_usable_address_is_explained() {
        let one = lan(&[("eth0", "192.168.1.5")]);
        for bind in ["127.0.0.1", "localhost", "::1"] {
            let err = local_address(&server(bind), &local(), &one).unwrap_err();
            assert!(err.contains("only accepts connections from this computer"));
        }
        let v6_only = lan(&[("eth0", "fd00::5")]);
        assert!(local_address(&server("0.0.0.0"), &local(), &v6_only).is_err());
        assert_eq!(
            local_address(&server("::"), &local(), &v6_only)
                .unwrap()
                .host,
            "fd00::5"
        );
    }

    #[test]
    fn only_real_lan_interfaces_count() {
        let lan = |name: &str, ip: &str| is_lan(name, ip.parse().unwrap());
        assert!(lan("eth0", "192.168.1.5") && lan("wlan0", "10.0.0.8") && lan("eth0", "fd00::5"));
        assert!(!lan("lo", "127.0.0.1") && !lan("docker0", "172.17.0.1"));
        assert!(!lan("br-1a2b3c", "172.18.0.1") && !lan("wg0", "10.8.0.2"));
        assert!(!lan("eth0", "203.0.113.9") && !lan("eth0", "fe80::1"));
    }
}
