//! Create a private user and network namespace before invoking stock bubblewrap.
//! Only the trusted launcher configures the TUN and the resolver sockets.

use rustix::thread::CapabilitySet;
use rustix::thread::CapabilitySets;
use rustix::thread::UnshareFlags;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::TcpListener;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::os::fd::RawFd;
use std::os::unix::fs::OpenOptionsExt;

// linux/ipv6_route.h. libc's in6_rtmsg fields are private.
#[repr(C)]
struct Ipv6Route {
    dst: libc::in6_addr,
    src: libc::in6_addr,
    gateway: libc::in6_addr,
    kind: u32,
    dst_len: u16,
    src_len: u16,
    metric: u32,
    info: libc::c_ulong,
    flags: u32,
    ifindex: libc::c_int,
}
const _: () = assert!(std::mem::size_of::<Ipv6Route>() == std::mem::size_of::<libc::in6_rtmsg>());

pub(super) fn create() -> io::Result<[File; 3]> {
    let uid = rustix::process::geteuid().as_raw();
    let gid = rustix::process::getegid().as_raw();
    namespace_step(
        UNSHARE_STEP,
        // SAFETY: this launcher is single-threaded and keeps its file descriptor table.
        unsafe {
            rustix::thread::unshare_unsafe(UnshareFlags::NEWUSER | UnshareFlags::NEWNET)
                .map_err(io::Error::from)
        },
    )?;
    namespace_step(
        UID_MAP_STEP,
        fs::write("/proc/self/uid_map", format!("{uid} {uid} 1\n")),
    )?;
    namespace_step(SETGROUPS_STEP, fs::write("/proc/self/setgroups", "deny"))?;
    namespace_step(
        GID_MAP_STEP,
        fs::write("/proc/self/gid_map", format!("{gid} {gid} 1\n")),
    )?;
    let tun = step(
        "open /dev/net/tun",
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/dev/net/tun"),
    )?;
    step(
        "bring the loopback interface up in the new network namespace",
        crate::proxy_routing::ensure_loopback_interface_up(),
    )?;
    // SAFETY: these Linux ioctl records consist of integers, byte arrays and
    // nullable pointers. Start with zeroed padding and set the active union
    // member to the type required by each specific ioctl before invoking it.
    unsafe {
        let name = c"codextun";
        let mut iface: libc::ifreq = std::mem::zeroed();
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            iface.ifr_name.as_mut_ptr(),
            name.to_bytes_with_nul().len(),
        );
        iface.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as i16;
        step(
            "ioctl(TUNSETIFF) to attach the codextun interface",
            ioctl(tun.as_raw_fd(), libc::TUNSETIFF, &mut iface),
        )?;
        let v4 = step(
            "bind an IPv4 socket for the interface ioctls",
            UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)),
        )?;
        let v6 = step(
            "bind an IPv6 socket for the interface ioctls",
            UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)),
        )?;
        step(
            "ioctl(SIOCGIFFLAGS) for codextun",
            ioctl(v4.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut iface),
        )?;
        iface.ifr_ifru.ifru_flags |= libc::IFF_UP as i16;
        step(
            "ioctl(SIOCSIFFLAGS) to bring codextun up",
            ioctl(v4.as_raw_fd(), libc::SIOCSIFFLAGS as _, &mut iface),
        )?;
        let index = libc::if_nametoindex(name.as_ptr()) as i32;
        if index == 0 {
            return Err(named(
                "if_nametoindex(codextun)",
                io::Error::last_os_error(),
            ));
        }
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as _;
        addr.sin_addr.s_addr = u32::from_ne_bytes([192, 0, 2, 1]);
        iface.ifr_ifru.ifru_addr = std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(addr);
        step(
            "ioctl(SIOCSIFADDR) for the codextun IPv4 address",
            ioctl(v4.as_raw_fd(), libc::SIOCSIFADDR as _, &mut iface),
        )?;
        addr.sin_addr.s_addr = u32::MAX;
        iface.ifr_ifru.ifru_netmask =
            std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(addr);
        step(
            "ioctl(SIOCSIFNETMASK) for the codextun IPv4 netmask",
            ioctl(v4.as_raw_fd(), libc::SIOCSIFNETMASK as _, &mut iface),
        )?;
        let mut addr6: libc::in6_ifreq = std::mem::zeroed();
        addr6.ifr6_addr.s6_addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).octets();
        addr6.ifr6_prefixlen = 128;
        addr6.ifr6_ifindex = index;
        step(
            "ioctl(SIOCSIFADDR) for the codextun IPv6 address",
            ioctl(v6.as_raw_fd(), libc::SIOCSIFADDR as _, &mut addr6),
        )?;
        let mut route: libc::rtentry = std::mem::zeroed();
        route.rt_dst.sa_family = libc::AF_INET as _;
        route.rt_genmask.sa_family = libc::AF_INET as _;
        route.rt_gateway.sa_family = libc::AF_INET as _;
        route.rt_flags = libc::RTF_UP;
        route.rt_dev = iface.ifr_name.as_mut_ptr();
        step(
            "ioctl(SIOCADDRT) for the codextun IPv4 default route",
            ioctl(v4.as_raw_fd(), libc::SIOCADDRT as _, &mut route),
        )?;
        let mut route6: Ipv6Route = std::mem::zeroed();
        route6.ifindex = index;
        route6.flags = u32::from(libc::RTF_UP);
        route6.metric = 1;
        step(
            "ioctl(SIOCADDRT) for the codextun IPv6 default route",
            ioctl(v6.as_raw_fd(), libc::SIOCADDRT as _, &mut route6),
        )?;
    }
    let dns = (Ipv4Addr::new(127, 0, 0, 53), 53);
    let udp = step(
        "bind the sandbox resolver UDP socket on 127.0.0.53:53",
        UdpSocket::bind(dns),
    )?;
    let tcp = step(
        "bind the sandbox resolver TCP listener on 127.0.0.53:53",
        TcpListener::bind(dns),
    )?;
    // Linux 5.12+ requires SETFCAP to map parent UID 0 into bwrap's nested
    // namespace. The inner stage verifies that bwrap dropped this final capability.
    let keep = if uid == 0 {
        CapabilitySet::SETFCAP
    } else {
        CapabilitySet::empty()
    };
    step(
        "prctl(PR_SET_NO_NEW_PRIVS) before the final capability drop",
        rustix::thread::set_no_new_privs(true).map_err(io::Error::from),
    )?;
    step(
        "capset to leave only the final launcher capability",
        rustix::thread::set_capabilities(
            None,
            CapabilitySets {
                effective: keep,
                permitted: keep,
                inheritable: CapabilitySet::empty(),
            },
        )
        .map_err(io::Error::from),
    )?;
    let [tun, udp, tcp] = [OwnedFd::from(tun), udp.into(), tcp.into()];
    let hand_off = |name, fd| {
        step(
            name,
            crate::proxy_lifecycle::move_fd_above_stdio(fd).map(File::from),
        )
    };
    Ok([
        hand_off("move the TUN descriptor above stdio", tun)?,
        hand_off("move the resolver UDP descriptor above stdio", udp)?,
        hand_off("move the resolver TCP descriptor above stdio", tcp)?,
    ])
}

// SAFETY: the caller pairs each request number with its exact Linux ABI record.
unsafe fn ioctl<T>(fd: RawFd, request: libc::Ioctl, record: &mut T) -> io::Result<()> {
    if unsafe { libc::ioctl(fd, request, record) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The steps [`create`] takes to get a usable private user and network namespace,
/// in the order it takes them: the `unshare(2)` call and the three writes that map
/// the caller's own IDs into the new namespace. The managed TCP tests probe these
/// same steps in a throwaway child (`tests/suite/managed_tcp.rs`) and name a
/// refusal with these same words, so a skipped test and a launcher failure point at
/// the one step the host refused.
pub const USER_NAMESPACE_STEPS: [&str; 4] = [
    "unshare(CLONE_NEWUSER | CLONE_NEWNET) a private user and network namespace",
    "write /proc/self/uid_map for the new user namespace",
    "write /proc/self/setgroups before the group map",
    "write /proc/self/gid_map for the new user namespace",
];

const UNSHARE_STEP: &str = USER_NAMESPACE_STEPS[0];
const UID_MAP_STEP: &str = USER_NAMESPACE_STEPS[1];
const SETGROUPS_STEP: &str = USER_NAMESPACE_STEPS[2];
const GID_MAP_STEP: &str = USER_NAMESPACE_STEPS[3];

/// Report which step of the private namespace setup an error came from, so the
/// launcher and `codex sandbox --transparent-tcp` name the syscall the host
/// refused instead of a bare errno. The original kind and errno text survive.
pub(crate) fn step<T>(name: &str, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|err| named(name, err))
}

pub(crate) fn named(name: &str, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{name}: {err}"))
}

/// [`step`] for the steps that create the user and network namespace, where an
/// `EPERM` is worth one more clue: Ubuntu restricts unprivileged user-namespace
/// creation and refuses exactly this call for a program with no AppArmor
/// profile, which is what this launcher stage is.
fn namespace_step<T>(name: &str, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|err| {
        let hint = apparmor_userns_denial_hint(&err).unwrap_or_default();
        io::Error::new(err.kind(), format!("{name}: {err}{hint}"))
    })
}

/// Explain a refused user or network namespace: `EPERM` plus a kernel that
/// restricts unprivileged user-namespace creation names the setting as the
/// likely cause, not as a certainty. Shared with the managed TCP tests, which
/// skip on the same refusal.
pub fn apparmor_userns_denial_hint(error: &io::Error) -> Option<String> {
    (error.raw_os_error() == Some(libc::EPERM) && apparmor_restricted_userns())
        .then(|| APPARMOR_USERNS_HINT.to_string())
}

const APPARMOR_RESTRICT_UNPRIVILEGED_USERNS: &str =
    "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

const APPARMOR_USERNS_HINT: &str = concat!(
    "; this host may refuse user namespaces to unprivileged programs: ",
    "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
    " reads 1, under which only a program whose AppArmor profile grants userns ",
    "(stock bubblewrap has one) may create a user namespace"
);

/// Whether this kernel currently restricts unprivileged user-namespace creation
/// to programs with an AppArmor profile that grants `userns`. This is a runtime
/// knob, so it is read here rather than inferred from the OS name or version:
/// the same build runs on hosts with and without the restriction.
fn apparmor_restricted_userns() -> bool {
    fs::read_to_string(APPARMOR_RESTRICT_UNPRIVILEGED_USERNS).is_ok_and(|value| value.trim() == "1")
}

#[cfg(test)]
#[path = "tcp_namespace_tests.rs"]
mod tests;
