use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, lchown};
use std::path::Path;

use anyhow::Context;
use nix::unistd::{Gid, Uid, geteuid, setgid, setgroups, setuid};
use tbt_sync_server::tls;

const FALLBACK_ID: u32 = 10001;
const HINT: &str = "remove `cap_drop` from the compose file, or set `user:` in it";

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    StayRoot,
    RunAs(u32, u32),
    TakeOver,
}

fn plan(owner: (u32, u32), root_is_unprivileged: bool) -> Plan {
    match owner {
        (0, _) if root_is_unprivileged => Plan::StayRoot,
        (0, _) => Plan::TakeOver,
        (uid, gid) => Plan::RunAs(uid, gid),
    }
}

fn is_remapped(uid_map: &str) -> bool {
    uid_map.split_whitespace().take(2).ne(["0", "0"])
}

pub fn drop_root(data: &Path) -> anyhow::Result<()> {
    if !geteuid().is_root() {
        return Ok(());
    }
    let owner = data
        .ancestors()
        .find_map(|p| fs::metadata(p).ok())
        .map_or((0, 0), |m| (m.uid(), m.gid()));
    let remapped = fs::read_to_string("/proc/self/uid_map").is_ok_and(|map| is_remapped(&map));
    let (uid, gid) = match plan(owner, remapped) {
        Plan::StayRoot => return Ok(()),
        Plan::RunAs(uid, gid) => (uid, gid),
        Plan::TakeOver => {
            take_over(data).with_context(|| {
                format!("cannot change the owner of {}: {HINT}", data.display())
            })?;
            (FALLBACK_ID, FALLBACK_ID)
        }
    };
    switch_to(uid, gid).with_context(|| format!("cannot switch to user {uid}:{gid}: {HINT}"))
}

fn take_over(data: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o770).create(data)?;
    for entry in fs::read_dir(data)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("sync.sqlite") {
            lchown(entry.path(), Some(FALLBACK_ID), Some(FALLBACK_ID))?;
        } else if name.starts_with(tls::CERT_FILE) || name.starts_with(tls::KEY_FILE) {
            let _ = lchown(entry.path(), Some(FALLBACK_ID), Some(FALLBACK_ID));
        }
    }
    lchown(data, Some(FALLBACK_ID), Some(FALLBACK_ID))
}

fn switch_to(uid: u32, gid: u32) -> nix::Result<()> {
    setgroups(&[])?;
    setgid(Gid::from_raw(gid))?;
    setuid(Uid::from_raw(uid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_as_the_owner_of_the_data_directory() {
        assert_eq!(plan((1000, 1001), false), Plan::RunAs(1000, 1001));
        assert_eq!(plan((1000, 1001), true), Plan::RunAs(1000, 1001));
    }

    #[test]
    fn root_owned_data_is_taken_over_unless_root_is_unprivileged() {
        assert_eq!(plan((0, 0), false), Plan::TakeOver);
        assert_eq!(plan((0, 0), true), Plan::StayRoot);
    }

    #[test]
    fn detects_a_user_namespace() {
        assert!(!is_remapped("         0          0 4294967295\n"));
        assert!(is_remapped("0 1000 1\n1 100000 65536\n"));
    }
}
