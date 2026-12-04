//! Read the kernel's mount namespace and block device metadata directly.
use super::{get_volume_space, DeviceType, VolumeInfo};
#[cfg(target_os = "linux")]
use anyhow::{Context, Result};
use chrono::Utc;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

#[cfg(target_os = "linux")]
pub(super) fn list() -> Result<Vec<VolumeInfo>> {
    let mounts = fs::read("/proc/self/mountinfo").context("Read Linux mount table")?;
    Ok(collect_volumes(
        &mounts,
        Path::new("/sys/dev/block"),
        Path::new("/dev/disk/by-label"),
    ))
}

fn block_device_type(sys_entry: &Path) -> DeviceType {
    let Ok(mut device) = sys_entry.canonicalize() else {
        return DeviceType::Unknown;
    };
    if device.join("partition").exists() {
        device.pop();
    }
    if device.join("md").is_dir() {
        return DeviceType::RAID;
    }
    if fs::read_to_string(device.join("device/type")).is_ok_and(|kind| kind.trim() == "SD") {
        return DeviceType::SD;
    }
    match fs::read_to_string(device.join("queue/rotational"))
        .as_deref()
        .map(str::trim)
    {
        Ok("0") => DeviceType::SSD,
        Ok("1") => DeviceType::HDD,
        _ => DeviceType::Unknown,
    }
}

struct Mount<'a> {
    dev: &'a str,
    root: &'a str,
    mount: &'a str,
    options: &'a str,
    kind: &'a str,
    source: &'a str,
}

fn parse_mount(line: &[u8]) -> Option<Mount<'_>> {
    // The IPC path is UTF-8. Never offer a lossy path as an offload source.
    let (left, right) = std::str::from_utf8(line).ok()?.split_once(" - ")?;
    let mut left = left.split_ascii_whitespace().skip(2);
    let mut right = right.split_ascii_whitespace();
    Some(Mount {
        dev: left.next()?,
        root: left.next()?,
        mount: left.next()?,
        options: left.next()?,
        kind: right.next()?,
        source: right.next()?,
    })
}

fn is_cloud_init_iso(kind: &str, options: &str, source: &str, labels: &Path) -> bool {
    if kind != "iso9660" || !options.split(',').any(|opt| opt == "ro") {
        return false;
    }
    let source = Path::new(source);
    let device = source.canonicalize().unwrap_or_else(|_| source.to_owned());
    // udev by-label links point to the kernel device (e.g. ../../vdc).
    ["cidata", "CIDATA", "config-2", "CONFIG-2"]
        .iter()
        .any(|label| {
            labels
                .join(label)
                .read_link()
                .is_ok_and(|target| target.file_name() == device.file_name())
        })
}

fn collect_volumes(mountinfo: &[u8], sys_blocks: &Path, labels: &Path) -> Vec<VolumeInfo> {
    let mounts: Vec<_> = mountinfo
        .split(|byte| *byte == b'\n')
        .filter_map(parse_mount)
        .collect();
    let whole_devices: HashSet<_> = mounts
        .iter()
        .filter(|m| m.root == "/")
        .map(|m| m.dev)
        .collect();
    let mut volumes = BTreeMap::new();
    for Mount {
        dev,
        root,
        mount,
        options,
        kind,
        source,
    } in mounts
    {
        let network = matches!(
            kind,
            "cifs" | "smb3" | "smbfs" | "nfs" | "nfs4" | "fuse.sshfs" | "davfs" | "davfs2"
        );
        if mount != "/" && !network && !source.starts_with("/dev/") && kind != "zfs" {
            continue;
        }
        // Local directory bind mounts share the capacity and identity of their
        // whole filesystem. Keep standalone bind roots and real subvolumes.
        if !network
            && root != "/"
            && whole_devices.contains(dev)
            && !matches!(kind, "btrfs" | "zfs")
        {
            continue;
        }
        if is_cloud_init_iso(kind, options, source, labels) {
            continue;
        }
        let mount_point = mount
            .replace(r"\040", " ")
            .replace(r"\011", "\t")
            .replace(r"\012", "\n")
            .replace(r"\134", "\\");
        let path = Path::new(&mount_point);
        if !path.is_absolute()
            || path.starts_with("/boot")
            || path.starts_with("/dev")
            || path.starts_with("/proc")
            || path.starts_with("/sys")
            || kind == "squashfs"
            || (!network && !path.is_dir())
        {
            continue;
        }
        let device_type = if network {
            DeviceType::Network
        } else {
            block_device_type(&sys_blocks.join(dev))
        };
        // stat/statvfs on an unreachable hard-mounted NFS server can hang
        // indefinitely. Inventory polling reads only local metadata. Offload
        // preflight still measures the chosen destination before writing.
        let space = if network {
            None
        } else {
            get_volume_space(path).ok()
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("/")
            .to_owned();
        let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, mount_point.as_bytes()).to_string();
        volumes.insert(
            mount_point.clone(),
            VolumeInfo {
                id,
                name,
                mount_point,
                device_type,
                total_bytes: space.as_ref().map_or(0, |space| space.total_bytes),
                available_bytes: space.map_or(0, |space| space.available_bytes),
                file_system: Some(kind.to_owned()),
                serial_number: None,
                is_mounted: true,
                last_seen_at: Some(Utc::now()),
                last_seen_by: None,
            },
        );
    }
    volumes.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn running_linux_root_has_capacity() {
        let volumes = list().unwrap();
        let root = volumes.iter().find(|v| v.mount_point == "/").unwrap();
        if root.device_type != DeviceType::Network {
            assert!(root.total_bytes > 0 && root.total_bytes >= root.available_bytes);
        }
    }

    #[test]
    fn local_bind_aliases_and_bootstrap_isos_do_not_look_like_extra_drives() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let labels = temp.path().join("labels");
        fs::create_dir(&labels).unwrap();
        symlink("../../vdc", labels.join("cidata")).unwrap();
        let mut table = String::new();
        for (name, dev, root, kind, source, options) in [
            (
                "runtime-bind",
                "8:1",
                "/containerd",
                "ext4",
                "/dev/sda1",
                "rw",
            ),
            ("local-disk", "8:1", "/", "ext4", "/dev/sda1", "rw"),
            ("standalone", "8:2", "/archive", "ext4", "/dev/sdb", "rw"),
            ("camera", "8:3", "/", "exfat", "/dev/sdc", "ro"),
            ("cloud-init", "8:4", "/", "iso9660", "/dev/vdc", "ro"),
            ("optical", "8:5", "/", "iso9660", "/dev/sr1", "ro"),
            ("btrfs-root", "8:6", "/", "btrfs", "/dev/sdd", "rw"),
            (
                "btrfs-snapshot",
                "8:6",
                "/@footage",
                "btrfs",
                "/dev/sdd",
                "ro",
            ),
            ("nas-root", "0:9", "/", "nfs4", "nas:/", "rw"),
            ("nas-subdir", "0:9", "/camera", "nfs4", "nas:/camera", "rw"),
        ] {
            let path = temp.path().join(name);
            fs::create_dir(&path).unwrap();
            let mount = path.to_string_lossy().replace(' ', r"\040");
            table.push_str(&format!(
                "42 1 {dev} {root} {mount} {options} - {kind} {source} {options}\n"
            ));
        }
        let names: Vec<_> = collect_volumes(table.as_bytes(), temp.path(), &labels)
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(
            names,
            [
                "btrfs-root",
                "btrfs-snapshot",
                "camera",
                "local-disk",
                "nas-root",
                "nas-subdir",
                "optical",
                "standalone"
            ]
        );
    }

    #[test]
    fn discovers_local_and_network_mounts_with_spaces_and_optional_fields() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let disk = temp.path().join("devices/sda");
        fs::create_dir_all(disk.join("sda1")).unwrap();
        fs::create_dir_all(disk.join("queue")).unwrap();
        fs::write(disk.join("queue/rotational"), "0\n").unwrap();
        fs::write(disk.join("sda1/partition"), "1\n").unwrap();
        let sys = temp.path().join("sys");
        fs::create_dir(&sys).unwrap();
        symlink(disk.join("sda1"), sys.join("8:1")).unwrap();

        let mut table = Vec::new();
        for (name, kind, source) in [
            ("A card", "exfat", "/dev/sda1"),
            ("Shuttle", "cifs", "//studio/shuttle"),
            ("NAS", "nfs4", "nas:/footage"),
            ("runtime", "tmpfs", "tmpfs"),
            ("system-image", "squashfs", "/dev/loop0"),
        ] {
            let path = temp.path().join(name);
            fs::create_dir(&path).unwrap();
            let escaped = path.to_str().unwrap().replace(' ', r"\040");
            table.extend_from_slice(
                format!("31 1 8:1 / {escaped} rw shared:2 - {kind} {source} rw\n").as_bytes(),
            );
        }
        let volumes = collect_volumes(&table, &sys, temp.path());
        assert_eq!(volumes.len(), 3);
        assert_eq!(
            (&*volumes[0].name, volumes[0].device_type),
            ("A card", DeviceType::SSD)
        );
        assert!(volumes[0].total_bytes > 0);
        for volume in &volumes[1..] {
            assert_eq!(volume.device_type, DeviceType::Network);
            assert_eq!((volume.total_bytes, volume.available_bytes), (0, 0));
        }
    }
}
