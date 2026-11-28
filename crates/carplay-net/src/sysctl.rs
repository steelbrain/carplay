//! Per-interface IPv6 sysctls under `/proc/sys/net/ipv6/conf/<iface>/`.

use std::fs;
use std::io;
use std::path::PathBuf;

/// `/proc/sys/net/ipv6/conf/<iface>/<key>`. `iface` must already be validated.
pub(crate) fn ipv6_conf(iface: &str, key: &str) -> PathBuf {
    PathBuf::from(format!("/proc/sys/net/ipv6/conf/{iface}/{key}"))
}

/// Reads a sysctl value, trimmed.
pub(crate) fn read(path: &PathBuf) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

/// Writes a sysctl value.
pub(crate) fn write(path: &PathBuf, value: &str) -> io::Result<()> {
    fs::write(path, value)
}
