//! Attach a queue on a deployment-owned persistent TAP, without QEMU scripts.

use std::{fs, net::Ipv4Addr, path::Path};

use anyhow::{Context as _, Result, ensure};
use sha2::{Digest as _, Sha256};
use tokio::process::Command;

const IFF_TAP: u16 = 0x0002;
const IFF_TUN: u16 = 0x0001;
const IFF_MULTI_QUEUE: u16 = 0x0100;
const IFF_PERSIST: u16 = 0x0800;
const IFF_UP: u16 = 0x0001;
const CAP_NET_ADMIN: u64 = 1 << 12;

pub(super) struct Attachment {
    name: String,
    guest_network: String,
    mac: [u8; 5],
}

impl Attachment {
    pub(super) fn open(
        name: &str,
        address: Ipv4Addr,
        prefix: u8,
        gateway: Ipv4Addr,
        dns: Ipv4Addr,
    ) -> Result<Self> {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "Yocto source TAP requires x86_64 Linux"
        );
        // QEMU opens the named TAP itself. It must be unable to create it if
        // the deployment removes it between inspection and QEMU startup.
        ensure!(
            !rustix::process::geteuid().is_root(),
            "Yocto source TAP requires an unprivileged worker"
        );
        let status = fs::read_to_string("/proc/self/status")?;
        let permitted = status
            .lines()
            .find_map(|line| line.strip_prefix("CapPrm:"))
            .context("missing Linux process capability state")?;
        ensure!(
            u64::from_str_radix(permitted.trim(), 16)? & CAP_NET_ADMIN == 0,
            "Yocto source TAP requires a worker without CAP_NET_ADMIN"
        );
        let path = Path::new("/sys/class/net").join(name);
        inspect(&path).with_context(|| format!("unusable source TAP {name}"))?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/net/tun")
            .context("opening /dev/net/tun for the source TAP")?;
        let mut mac = [0; 5];
        mac.copy_from_slice(&Sha256::digest(name.as_bytes())[..5]);
        Ok(Self {
            name: name.to_owned(),
            guest_network: format!(" ubs.net={address}/{prefix},{gateway},{dns}"),
            mac,
        })
    }

    pub(super) fn add_to(self, command: &mut Command) -> String {
        let Self {
            name,
            guest_network,
            mac: [a, b, c, d, e],
        } = self;
        command.args([
            "-netdev",
            &format!("tap,id=source,ifname={name},script=no,downscript=no"),
            "-device",
            &format!("virtio-net-pci,netdev=source,mac=02:{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}"),
        ]);
        guest_network
    }
}

fn inspect(path: &Path) -> Result<u32> {
    let flags = |key| -> Result<u16> {
        let value = fs::read_to_string(path.join(key))?;
        Ok(u16::from_str_radix(
            value.trim().trim_start_matches("0x"),
            16,
        )?)
    };
    let toggles = IFF_TUN | IFF_TAP | IFF_PERSIST | IFF_MULTI_QUEUE;
    ensure!(
        flags("tun_flags")? & toggles == IFF_TAP | IFF_PERSIST,
        "source TAP must already exist, be persistent, and use a single queue"
    );
    ensure!(flags("flags")? & IFF_UP != 0, "source TAP must be up");
    Ok(fs::read_to_string(path.join("ifindex"))?.trim().parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_up_persistent_single_queue_tap_can_be_opened() -> Result<()> {
        let sysfs = tempfile::tempdir()?;
        let path = sysfs.path();
        assert!(inspect(path).is_err());
        fs::write(path.join("ifindex"), "17\n")?;
        for flags in [
            IFF_TUN | IFF_PERSIST,
            IFF_TAP,
            IFF_TAP | IFF_PERSIST | IFF_MULTI_QUEUE,
        ] {
            fs::write(path.join("tun_flags"), format!("0x{flags:x}\n"))?;
            fs::write(path.join("flags"), "0x1\n")?;
            assert!(inspect(path).is_err(), "{flags:x}");
        }
        fs::write(path.join("tun_flags"), "0x4802\n")?;
        fs::write(path.join("flags"), "0x0\n")?;
        assert!(inspect(path).is_err());
        fs::write(path.join("flags"), "0x1\n")?;
        assert_eq!(inspect(path)?, 17);
        Ok(())
    }
}
