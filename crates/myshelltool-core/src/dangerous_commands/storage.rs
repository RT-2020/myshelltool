//! Storage mutations whose effect includes data loss or replacement of disk metadata.

pub(super) fn catastrophic(program: &str, args: &[&str]) -> bool {
    if matches!(args, ["--help" | "--version" | "-h" | "-V"]) {
        return false;
    }
    match program {
        "mke2fs" | "mkfs.ext2" | "mkfs.ext3" | "mkfs.ext4" => !short_preview(
            args,
            'n',
            &[
                'b', 'C', 'd', 'D', 'e', 'E', 'g', 'G', 'i', 'I', 'J', 'L', 'm', 'M', 'N', 'o',
                'O', 'r', 't', 'T', 'U',
            ],
        ),
        "mkfs.xfs" => !short_preview(
            args,
            'N',
            &['b', 'd', 'i', 'l', 'L', 'm', 'n', 'p', 'r', 's'],
        ),
        name if name == "mkfs" || name.starts_with("mkfs.") => true,
        "mkdosfs" | "mkswap" | "newfs" | "newfs_msdos" | "newfs_exfat" | "mkhfs" | "mkntfs"
        | "mkxfs" => true,
        "dd" => args
            .iter()
            .any(|argument| argument.strip_prefix("of=").is_some_and(block_target)),
        "tee" | "shred" | "truncate" => operands(args).any(block_target),
        "cp" | "install" => copy_to_device(args),
        "rsync" => {
            option(args, &["write-devices"], "") && operands(args).last().is_some_and(block_target)
        }
        "wipefs" => !read_only(args, &["no-act"], 'n') && option(args, &["all", "offset"], "ao"),
        "blkdiscard" => !read_only(args, &["dry-run"], '\0'),
        "blkzone" => matches!(args.first(), Some(&"reset" | &"finish")),
        "badblocks" => option(args, &[], "w"),
        "hdparm" => option(
            args,
            &[
                "security-erase",
                "security-erase-enhanced",
                "security-set-pass",
                "sanitize-block-erase",
                "sanitize-crypto-scramble",
                "sanitize-overwrite",
                "trim-sector-ranges",
                "trim-sector-ranges-stdin",
                "dco-restore",
                "write-sector",
            ],
            "",
        ),
        "nvme" => match args {
            ["format" | "sanitize" | "delete-ns" | "write" | "write-zeroes" | "write-uncor", ..]
            | ["zns", "reset-zone" | "finish-zone" | "zone-append", ..] => true,
            ["dsm", rest @ ..] => option(rest, &["ad", "attributes"], "da"),
            _ => false,
        },
        "sg_format" => option(args, &["format", "resize"], "Fr"),
        "sg_sanitize" => option(args, &["block", "crypto", "overwrite"], "BCO"),
        "sg_unmap" => !read_only(args, &["dry-run"], 'd'),
        "sg_write_same" | "sg_write_long" => true,
        "parted" => parted(args),
        "fdisk" => !['l', 'x', 's']
            .into_iter()
            .any(|flag| read_only(args, &["list", "list-details", "getsz"], flag)),
        "gdisk" => !read_only(args, &["list"], 'l'),
        "cfdisk" | "cgdisk" => true,
        "sfdisk" => sfdisk(args),
        "sgdisk" => sgdisk(args),
        "partedUtil" | "partedutil" => matches!(
            args.first(),
            Some(&"setptbl" | &"delete" | &"resize" | &"fixGpt")
        ),
        "pvcreate" | "pvremove" | "vgremove" | "lvremove" | "lvreduce" => true,
        "vgcfgrestore" => !read_only(args, &["list"], 'l'),
        "vgreduce" => option(args, &["removemissing"], ""),
        "pvresize" => option(args, &["setphysicalvolumesize"], ""),
        "pvck" => option(args, &["repair", "repairtype"], ""),
        "lvresize" => !is_lvm_growth(args),
        "lvconvert" => option(args, &["merge", "mergethin", "mergemirrors"], ""),
        "lvm" => args
            .split_first()
            .is_some_and(|(verb, rest)| *verb != "lvm" && catastrophic(verb, rest)),
        "mdadm" => option(
            args,
            &[
                "create",
                "build",
                "grow",
                "zero-superblock",
                "kill-subarray",
            ],
            "CBG",
        ),
        "zpool" => match args {
            ["create", tail @ ..] => !read_only(tail, &[], 'n'),
            ["destroy" | "labelclear", ..] => true,
            ["import" | "clear", tail @ ..] => {
                option(tail, &[], "FXT") && !read_only(tail, &[], 'n')
            }
            _ => false,
        },
        "zfs" => match args {
            ["destroy", tail @ ..] => !read_only(tail, &[], 'n'),
            ["rollback", ..] => true,
            ["receive" | "recv", tail @ ..] => option(tail, &[], "F") && !read_only(tail, &[], 'n'),
            _ => false,
        },
        "btrfs" => btrfs(args),
        "xfs_repair" => option(args, &[], "L") && !read_only(args, &[], 'n'),
        "resize2fs" => {
            !read_only(args, &[], 'P') && (option(args, &[], "M") || operands(args).count() >= 2)
        }
        "cryptsetup" => cryptsetup(args),
        "diskutil" => matches!(
            args,
            [
                "eraseDisk"
                    | "eraseVolume"
                    | "partitionDisk"
                    | "zeroDisk"
                    | "secureErase"
                    | "resetFusion",
                ..
            ] | [
                "apfs",
                "deleteContainer" | "deleteVolume" | "deleteVolumeGroup" | "eraseVolume",
                ..
            ] | ["coreStorage" | "cs", "delete" | "deleteVolume", ..]
        ),
        _ => false,
    }
}

/// Internal storage tools have different short flags. Only recognize a short
/// option at the head, or in an alphabetic flag cluster. Operands after `--`
/// cannot turn a destructive operation into a preview.
fn option(args: &[&str], long: &[&str], short: &str) -> bool {
    args.iter().take_while(|arg| **arg != "--").any(|arg| {
        if let Some(name) = arg.strip_prefix("--") {
            let name = name.split('=').next().unwrap_or_default();
            long.iter()
                .any(|option| name.len() >= 2 && option.starts_with(name))
        } else if let Some(cluster) = arg.strip_prefix('-') {
            let mut flags = cluster.chars();
            flags.next().is_some_and(|flag| short.contains(flag))
                || cluster.bytes().all(|byte| byte.is_ascii_alphabetic())
                    && flags.any(|flag| short.contains(flag))
        } else {
            false
        }
    })
}

fn read_only(args: &[&str], long: &[&str], short: char) -> bool {
    args.iter().take_while(|arg| **arg != "--").any(|arg| {
        arg.strip_prefix("--")
            .is_some_and(|name| long.contains(&name))
            || arg
                .strip_prefix('-')
                .is_some_and(|name| name.len() == 1 && name.starts_with(short))
    })
}

fn short_preview(args: &[&str], requested: char, takes_value: &[char]) -> bool {
    let mut args = args.iter().copied().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        let Some(short) = arg.strip_prefix('-').filter(|arg| arg.len() == 1) else {
            continue;
        };
        let flag = short.as_bytes()[0] as char;
        if flag == requested {
            return true;
        }
        if takes_value.contains(&flag) {
            args.next();
        }
    }
    false
}

fn operands<'a>(args: &'a [&str]) -> impl Iterator<Item = &'a str> + Clone {
    let mut end_of_options = false;
    args.iter().copied().filter(move |arg| {
        if end_of_options {
            return true;
        }
        if *arg == "--" {
            end_of_options = true;
        }
        !arg.starts_with('-') || *arg == "-"
    })
}

fn copy_to_device(args: &[&str]) -> bool {
    let mut args = operands(args);
    args.next().is_some() && args.last().is_some_and(block_target)
}

fn parted(args: &[&str]) -> bool {
    if option(args, &["fix"], "f") {
        return true;
    }
    let mut verbs = operands(args).peekable();
    if verbs.peek().is_some_and(|arg| arg.starts_with('/')) {
        verbs.next();
    }
    if verbs.peek() == Some(&"help") && verbs.clone().count() <= 2 {
        return false;
    }
    match verbs.peek() {
        None => !read_only(args, &["list"], 'l'),
        Some(_) => verbs.flat_map(str::split_ascii_whitespace).any(|verb| {
            [
                "mklabel",
                "mktable",
                "mkpart",
                "mkpartfs",
                "rm",
                "resizepart",
                "resize",
                "move",
                "name",
                "set",
                "toggle",
                "type",
                "rescue",
                "cp",
            ]
            .into_iter()
            .any(|write| write.starts_with(verb))
        }),
    }
}

fn sfdisk(args: &[&str]) -> bool {
    if read_only(args, &["no-act"], 'n') {
        return false;
    }
    if option(
        args,
        &[
            "append",
            "delete",
            "activate",
            "wipe",
            "wipe-partitions",
            "relocate",
        ],
        "aN",
    ) {
        return true;
    }
    if option(
        args,
        &["part-type", "part-label", "part-uuid", "part-attrs"],
        "",
    ) {
        return operands(args).count() > 2;
    }
    if option(args, &["disk-id"], "") {
        return operands(args).count() > 1;
    }
    !['d', 'l', 'F', 's', 'v', 'J'].into_iter().any(|flag| {
        read_only(
            args,
            &["dump", "list", "list-free", "show-size", "verify", "json"],
            flag,
        )
    })
}

fn sgdisk(args: &[&str]) -> bool {
    if read_only(args, &["pretend"], 'P') {
        return false;
    }
    const MUTATIONS: &[&str] = &[
        "zap",
        "zap-all",
        "clear",
        "new",
        "largest-new",
        "delete",
        "change-name",
        "typecode",
        "partition-guid",
        "disk-guid",
        "randomize-guids",
        "replicate",
        "load-backup",
        "move-second-header",
        "mbrtogpt",
        "gpttombr",
        "hybrid",
        "sort",
        "swap",
        "transpose",
    ];
    if option(args, MUTATIONS, "zZondectuUGRlegmhs") {
        return true;
    }
    let mut args = args.iter().copied().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        let attrs = match arg {
            "-A" | "--attributes" => args.next(),
            _ => arg
                .strip_prefix("--attributes=")
                .or_else(|| arg.strip_prefix("-A")),
        };
        if attrs.is_some_and(|attrs| {
            attrs != "list"
                && !attrs
                    .split(':')
                    .nth(1)
                    .is_some_and(|verb| matches!(verb, "show" | "get"))
        }) {
            return true;
        }
    }
    false
}

fn is_lvm_growth(args: &[&str]) -> bool {
    let mut args = args.iter().copied().take_while(|arg| *arg != "--");
    let mut growth = false;
    while let Some(arg) = args.next() {
        let size = match arg {
            "-L" | "-l" | "--size" | "--extents" => Some(args.next().unwrap_or_default()),
            _ => ["--size=", "--extents=", "-L", "-l"]
                .iter()
                .find_map(|prefix| arg.strip_prefix(prefix)),
        };
        if let Some(size) = size {
            if growth || !size.starts_with('+') {
                return false;
            }
            growth = true;
        }
    }
    growth
}

fn btrfs(args: &[&str]) -> bool {
    match args {
        ["subvolume" | "subvol" | "sub", "delete" | "del", ..] => true,
        ["rescue", "zero-log" | "chunk-recover" | "super-recover" | "clear-uuid-tree" | "fix-device-size", ..] => {
            true
        }
        ["check", rest @ ..] => option(rest, &["repair", "init-csum-tree", "init-extent-tree"], ""),
        ["filesystem", "resize", rest @ ..] => operands(rest).next().is_some_and(|size| {
            let size = size.split_once(':').map_or(size, |(_, size)| size);
            size != "max" && !size.starts_with('+')
        }),
        _ => false,
    }
}

fn cryptsetup(args: &[&str]) -> bool {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if matches!(
            arg,
            "--header" | "--key-file" | "--key-slot" | "--type" | "--token-id" | "-d" | "-S" | "-M"
        ) {
            args.next();
        } else if !arg.starts_with('-') {
            return matches!(
                arg,
                "luksFormat"
                    | "erase"
                    | "luksErase"
                    | "luksKillSlot"
                    | "luksRemoveKey"
                    | "luksHeaderRestore"
            );
        }
    }
    false
}

/// Recognize literal Unix disk names and the namespaces that alias them. The
/// remote machine's symlink table and shell expansion values are unavailable.
pub(super) fn block_target(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    match parts.as_slice() {
        ["dev", "mapper", name] => *name != "control",
        ["dev", "disk" | "block" | "gpt" | "gptid" | "zvol" | "raw", _, ..] => true,
        ["dev", "md", _, ..] => true,
        ["dev", name] => block_name(name),
        _ => false,
    }
}

fn block_name(name: &str) -> bool {
    if name.starts_with('$') || name.starts_with(['*', '?', '[']) {
        return true;
    }
    let has_number = [
        "nvme", "mmcblk", "dm-", "md", "loop", "nbd", "zram", "rbd", "bcache", "sr", "scd", "fd",
        "disk", "rdisk", "ada", "da", "vtbd", "vnd", "ccd", "ublkb", "pmem", "ram", "sg",
        "mtdblock",
    ]
    .iter()
    .any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|suffix| {
            suffix.starts_with(|value: char| {
                value.is_ascii_digit() || matches!(value, '*' | '?' | '[' | '$')
            })
        })
    });
    let has_disk_letter = ["sd", "hd", "vd", "xvd", "dasd"].iter().any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"*?[]$".contains(&byte))
        })
    });
    has_number || has_disk_letter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_common_storage_mutations() {
        for (program, args) in [
            ("mkfs.ext4", ["/dev/vda1"].as_slice()),
            ("mkswap", &["/dev/disk/by-label/swap"]),
            ("dd", &["if=fixture.img", "of=/dev/nvme0n1"]),
            ("cp", &["fixture.img", "/dev/mapper/fixture"]),
            ("shred", &["/dev/disk/by-id/fixture"]),
            ("wipefs", &["--all", "/dev/vdb"]),
            ("wipefs", &["--al", "/dev/vdb"]),
            ("blkdiscard", &["/dev/vdb"]),
            ("nvme", &["sanitize", "/dev/nvme0"]),
            ("nvme", &["zns", "reset-zone", "/dev/nvme0n1"]),
            ("hdparm", &["--security-erase", "fixture", "/dev/vdb"]),
            ("parted", &["--script", "/dev/vdb", "mklabel", "gpt"]),
            ("parted", &["/dev/vdb", "rm", "1"]),
            ("parted", &["/dev/vdb", "mkp", "primary"]),
            ("parted", &["--fix", "/dev/vdb", "print"]),
            ("fdisk", &["/dev/vdb"]),
            ("sfdisk", &["--delete", "/dev/vdb", "1"]),
            ("sfdisk", &["--part-uuid", "/dev/vdb", "1", "fixture"]),
            ("sgdisk", &["--zap-all", "/dev/vdb"]),
            ("sgdisk", &["--attributes=1:set:60", "/dev/vdb"]),
            ("lvm", &["lvremove", "fixture/volume"]),
            ("lvresize", &["-L", "-1G", "fixture/volume"]),
            ("lvresize", &["-L+2G", "--size=1G", "fixture/volume"]),
            ("vgcfgrestore", &["fixture"]),
            ("mdadm", &["--zero-superblock", "/dev/vdb"]),
            ("zpool", &["destroy", "fixture"]),
            ("zfs", &["rollback", "fixture/volume@saved"]),
            ("zfs", &["receive", "-F", "fixture/volume"]),
            ("btrfs", &["check", "--repair", "/dev/vdb"]),
            ("btrfs", &["subvolume", "delete", "/mnt/fixture"]),
            ("btrfs", &["sub", "del", "/mnt/fixture"]),
            ("btrfs", &["filesystem", "resize", "1:-1G", "/mnt/fixture"]),
            (
                "cryptsetup",
                &["--header", "fixture", "luksErase", "/dev/vdb"],
            ),
            ("diskutil", &["apfs", "deleteContainer", "disk9s1"]),
        ] {
            assert!(catastrophic(program, args), "{program} {args:?}");
        }
    }

    #[test]
    fn preserves_queries_previews_and_ordinary_file_targets() {
        for (program, args) in [
            ("mkfs.ext4", ["-n", "fixture.img"].as_slice()),
            ("dd", &["if=/dev/vdb", "of=backup.img"]),
            ("dd", &["if=/dev/zero", "of=/dev/null"]),
            ("cp", &["/dev/vdb", "fixture.img"]),
            ("tee", &["/dev/stdout", "test.log"]),
            ("shred", &["single-test-file"]),
            ("wipefs", &["/dev/vdb"]),
            ("wipefs", &["--no-act", "--all", "/dev/vdb"]),
            ("nvme", &["list"]),
            ("nvme", &["sanitize-log", "/dev/nvme0"]),
            ("parted", &["/dev/vdb", "unit", "MiB", "print", "free"]),
            ("parted", &["help", "mklabel"]),
            ("fdisk", &["--list", "/dev/vdb"]),
            ("sfdisk", &["--part-uuid", "/dev/vdb", "1"]),
            ("sfdisk", &["--dump", "/dev/vdb"]),
            ("sgdisk", &["-i1", "--print", "/dev/vdb"]),
            ("sgdisk", &["--attributes=1:show", "/dev/vdb"]),
            ("lvm", &["lvs"]),
            ("lvresize", &["-L", "+2G", "fixture/volume"]),
            ("vgcfgrestore", &["--list", "fixture"]),
            ("mdadm", &["--detail", "/dev/md0"]),
            ("zpool", &["status", "fixture"]),
            ("zpool", &["import", "-F", "-n", "fixture"]),
            ("zfs", &["destroy", "-n", "fixture/volume@saved"]),
            ("btrfs", &["filesystem", "resize", "max", "/mnt/fixture"]),
            ("cryptsetup", &["luksDump", "/dev/vdb"]),
            ("diskutil", &["list"]),
        ] {
            assert!(!catastrophic(program, args), "{program} {args:?}");
        }
    }

    #[test]
    fn query_markers_only_apply_to_the_relevant_tool_and_option_position() {
        assert!(catastrophic("wipefs", &["--all", "--", "-n", "/dev/vdb"]));
        assert!(catastrophic(
            "zfs",
            &["destroy", "--", "-n", "fixture/volume"]
        ));
        assert!(catastrophic("sfdisk", &["--list", "--delete", "/dev/vdb"]));
        assert!(catastrophic("mkfs.ext4", &["-L", "-n", "/dev/vdb"]));
        assert!(catastrophic("mkfs.xfs", &["-L", "-N", "/dev/vdb"]));
        assert!(!catastrophic("printf", &["mkfs /dev/vdb"]));
        assert!(!catastrophic("lsblk", &["/dev/vdb"]));
    }

    #[test]
    fn distinguishes_block_devices_from_character_sinks_and_similar_filenames() {
        for path in [
            "/dev/vdb",
            "/dev/nvme0n1p1",
            "/dev/disk/by-label/fixture",
            "/dev/mapper/fixture",
            "/dev/mmcblk0p2",
            "/dev/md/fixture",
            "/dev/rdisk4s2",
            "/dev/./xvda2",
            "/dev/vd*",
        ] {
            assert!(block_target(path), "{path}");
        }
        for path in [
            "/dev/null",
            "/dev/stdout",
            "/dev/zero",
            "/dev/tty0",
            "/dev/fd/1",
            "/dev/mapper/control",
            "/tmp/dev/vdb",
            "/dev/../tmp/vdb",
            "/devices/vdb",
            "/dev/vdb/status",
        ] {
            assert!(!block_target(path), "{path}");
        }
    }
}
