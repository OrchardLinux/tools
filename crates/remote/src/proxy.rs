//! A connection to a device through its own USB network interface.
//!
//! Every Orchard system on USB has the same address (172.16.42.1), each on
//! a network of its own with this computer. With two devices on the cable
//! the address alone reaches whichever the computer's routing picks, so
//! `ssh` connects through `orchard net-proxy`, which opens the connection
//! bound to the device's interface and passes the bytes both ways.
use crate::serial::quote;
use orchard_cache::{Code, Error, Result};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// How long the connection may take to open, as `ssh`'s own ConnectTimeout.
const CONNECT: Duration = Duration::from_secs(8);

/// The `ProxyCommand` that reaches `ssh`'s address through `interface`,
/// with `program` being this orchard.
pub fn command(program: &str, interface: &str) -> String {
    // ssh hands the line to the user's shell: every word is quoted. %h and
    // %p are ssh's own, an address and a port it checked; any other % is
    // doubled, which ssh reads as one.
    let program = quote(program).replace('%', "%%");
    format!("{program} net-proxy --interface {} %h %p", quote(interface))
}

/// Resolve the named unit inside the proxy process, rather than freezing a
/// Linux interface name in the SSH command line.
#[cfg(target_os = "linux")]
pub(crate) fn unit_command(program: &str, unit: &str) -> String {
    let program = quote(program).replace('%', "%%");
    format!("{program} net-proxy --unit {} %h %p", quote(unit).replace('%', "%%"))
}

/// The network interface of the Orchard system whose unit is `unit`, or of
/// the only one connected for `any`. `names` are the device names `ssh`
/// knows, said when `any` finds several.
pub fn interface_of(unit: &str, names: &[String]) -> Result<String> {
    let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
    let systems: Vec<_> = listed.into_iter().filter(|d| d.mode == orchard_usb::Mode::Linux && d.system.is_some()).collect();
    let interfaces = orchard_usb::network_interfaces(&systems);
    interface_of_in(unit, names, &systems, &interfaces)
}

fn interface_of_in(unit: &str, names: &[String], systems: &[orchard_usb::Device], interfaces: &[Option<String>]) -> Result<String> {
    let found: Vec<(&orchard_usb::Device, &Option<String>)> =
        systems.iter().zip(interfaces).filter(|(d, _)| unit == "any" || d.identity.unit.as_deref() == Some(unit)).collect();
    match found.as_slice() {
        [] if unit == "any" => Err(Error::new(Code::NotFound, "no Orchard system is connected on USB")),
        [] => Err(Error::new(Code::NotFound, "that device is not connected on USB")),
        [(_, Some(interface))] => Ok(interface.clone()),
        [(_, None)] => Err(Error::new(Code::NotFound, "the device's USB network isn't up on this computer")),
        _ => Err(Error::new(Code::InvalidInput, match names {
            [] => "several devices are connected: connect one at a time".to_owned(),
            names => format!("several devices are connected: ssh to one by its name ({})", names.join(", ")),
        })),
    }
}

/// Opens a connection to `host`:`port` through `interface`.
pub fn connect(interface: &str, host: &str, port: u16) -> Result<TcpStream> {
    if !orchard_usb::network_interface_name(interface) {
        return Err(Error::new(Code::InvalidInput, format!("{interface:?} is not a network interface")));
    }
    let address = (host, port)
        .to_socket_addrs()
        .map_err(|e| Error::new(Code::InvalidInput, format!("{host}: {e}")))?
        .next()
        .ok_or_else(|| Error::new(Code::InvalidInput, format!("{host} has no address")))?;
    let socket = bound(interface, &address)?;
    socket
        .connect_timeout(&address.into(), CONNECT)
        .map_err(|e| Error::new(Code::Io, format!("{address} through {interface}: {e}")))?;
    Ok(socket.into())
}

#[cfg(target_vendor = "apple")]
fn bound(interface: &str, address: &SocketAddr) -> Result<socket2::Socket> {
    use socket2::{Domain, Socket, Type};
    let failed = |e: std::io::Error| Error::new(Code::Io, format!("{interface}: {e}"));
    let name = std::ffi::CString::new(interface).expect("checked: no NUL");
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    let index = std::num::NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })
        .ok_or_else(|| Error::new(Code::NotFound, format!("this computer has no network interface {interface}")))?;
    let socket = Socket::new(Domain::for_address(*address), Type::STREAM, None).map_err(failed)?;
    match address {
        SocketAddr::V4(_) => socket.bind_device_by_index_v4(Some(index)),
        SocketAddr::V6(_) => socket.bind_device_by_index_v6(Some(index)),
    }
    .map_err(failed)?;
    Ok(socket)
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn bound(interface: &str, address: &SocketAddr) -> Result<socket2::Socket> {
    use socket2::{Domain, Socket, Type};
    let failed = |e: std::io::Error| Error::new(Code::Io, format!("{interface}: {e}"));
    let socket = Socket::new(Domain::for_address(*address), Type::STREAM, None).map_err(failed)?;
    match socket.bind_device(Some(interface.as_bytes())) {
        Ok(()) => {}
        // Kernels before 5.7 bind a socket to an interface only for root.
        // SSH must come up all the same: the connection then goes where the
        // routing sends it, which is the device whenever it is the only one.
        Err(e) if binding_refused(&e) => {}
        Err(e) => return Err(failed(e)),
    }
    Ok(socket)
}

/// Whether the kernel refused to bind a socket to an interface for lack of
/// privilege, rather than for a reason that would fail the connection too.
#[cfg_attr(target_vendor = "apple", allow(dead_code))]
fn binding_refused(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES))
}

/// Connects through `interface` and passes standard input to the device and
/// what it sends to standard output, until the device closes the
/// connection.
pub fn run(interface: &str, host: &str, port: u16) -> Result<()> {
    let stream = connect(interface, host, port)?;
    let mut sending = stream.try_clone().map_err(|e| Error::new(Code::Io, e.to_string()))?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut sending);
        // ssh closed its end: the device sees the end of what is sent.
        let _ = sending.shutdown(Shutdown::Write);
    });
    pass(stream, std::io::stdout().lock())
}

/// Copies what the device sends to `out` as it comes.
fn pass(mut stream: TcpStream, mut out: impl Write) -> Result<()> {
    let mut block = vec![0u8; 64 * 1024];
    loop {
        let n = match stream.read(&mut block) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::new(Code::Io, e.to_string())),
        };
        // ssh has gone: nothing more to pass.
        if out.write_all(&block[..n]).and_then(|_| out.flush()).is_err() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn the_command_is_quoted_for_the_shell() {
        assert_eq!(command("/opt/orchard/bin/orchard", "en7"), "/opt/orchard/bin/orchard net-proxy --interface en7 %h %p");
        assert_eq!(command("/Users/a b/orchard", "en7"), "'/Users/a b/orchard' net-proxy --interface en7 %h %p");
        assert_eq!(command("/tmp/100%/orchard", "en7"), "/tmp/100%%/orchard net-proxy --interface en7 %h %p");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_unit_command_uses_the_existing_unit_selector() {
        assert_eq!(
            unit_command("/opt/orchard with spaces/100%/orchard", "0123456789ab"),
            "'/opt/orchard with spaces/100%%/orchard' net-proxy --unit 0123456789ab %h %p",
        );
    }

    fn installed(unit: &str, location: &str) -> orchard_usb::Device {
        orchard_usb::Device {
            mode: orchard_usb::Mode::Linux,
            system: Some(orchard_usb::System::Installed),
            location: location.into(),
            address: 1,
            product: None,
            identity: orchard_usb::Identity { unit: Some(unit.into()), ..Default::default() },
            approval_pending: false,
        }
    }

    #[test]
    fn the_unit_resolves_to_its_current_interface_not_a_reused_name() {
        let selected = installed("0123456789ab", "001-2.3");
        let foreign = installed("abcdef012345", "001-2.4");
        let systems = [selected, foreign];
        let initial = [Some("usb0".into()), Some("usb1".into())];
        let renamed = [Some("enx020000000001".into()), Some("usb0".into())];
        assert_eq!(interface_of_in("0123456789ab", &[], &systems, &initial).unwrap(), "usb0");
        assert_eq!(interface_of_in("0123456789ab", &[], &systems, &renamed).unwrap(), "enx020000000001");
        assert_eq!(interface_of_in("abcdef012345", &[], &systems, &renamed).unwrap(), "usb0");
    }

    #[test]
    fn a_named_unit_is_not_replaced_by_another_device() {
        let foreign = installed("abcdef012345", "001-2.4");
        assert_eq!(
            interface_of_in("0123456789ab", &[], &[foreign.clone()], &[Some("usb0".into())]).unwrap_err().code,
            Code::NotFound,
        );
        let selected = installed("0123456789ab", "001-2.3");
        assert_eq!(
            interface_of_in("0123456789ab", &[], &[selected, foreign], &[None, Some("usb0".into())]).unwrap_err().code,
            Code::NotFound,
        );
    }

    #[test]
    fn an_ambiguous_unit_or_any_with_multiple_devices_is_refused() {
        let first = installed("0123456789ab", "001-2.3");
        let duplicate = installed("0123456789ab", "001-2.4");
        let systems = [first, duplicate];
        let interfaces = [Some("usb0".into()), Some("usb1".into())];
        for unit in ["0123456789ab", "any"] {
            assert_eq!(interface_of_in(unit, &[], &systems, &interfaces).unwrap_err().code, Code::InvalidInput);
        }
    }

    #[test]
    fn only_a_missing_privilege_falls_back_to_a_plain_connection() {
        let error = |code| std::io::Error::from_raw_os_error(code);
        assert!(binding_refused(&error(libc::EPERM)) && binding_refused(&error(libc::EACCES)));
        assert!(!binding_refused(&error(libc::ENODEV)) && !binding_refused(&error(libc::EINVAL)));
    }

    #[test]
    fn a_name_that_is_no_interface_is_refused() {
        for bad in ["", "en7 x", "-oX"] {
            assert_eq!(connect(bad, "127.0.0.1", 22).unwrap_err().code, Code::InvalidInput);
        }
    }

    /// The loopback interface stands in for a device's: the connection is
    /// bound to it and carries bytes both ways.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn connects_through_the_interface_named() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut said = [0u8; 5];
            peer.read_exact(&mut said).unwrap();
            peer.write_all(b"hello back").unwrap();
            said
        });
        let mut stream = connect("lo0", "127.0.0.1", port).unwrap();
        stream.write_all(b"hello").unwrap();
        let mut out = Vec::new();
        let reader = stream.try_clone().unwrap();
        assert_eq!(&server.join().unwrap(), b"hello");
        pass(reader, &mut out).unwrap();
        assert_eq!(out, b"hello back");
        // An interface this computer does not have.
        assert_eq!(connect("en999", "127.0.0.1", port).unwrap_err().code, Code::NotFound);
    }
}
