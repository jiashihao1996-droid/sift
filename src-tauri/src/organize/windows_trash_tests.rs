// ============================================================
// Sift - Windows Recycle Bin Tests
// Runs the real `trash` crate against the real Recycle Bin: what it takes
// must be found there, and what it cannot take must come back as an error
// with the file untouched, never deleted for good. Only synthetic files in
// temp folders are used, and what they leave in the Recycle Bin is purged.
// Tests that attach virtual disks or need an administrative share run on
// GitHub's runners only: they need an elevated process.
// ============================================================

use super::delete_batch::{delete_pairs, SystemTrash, Trash};
use super::no_trash::TrashOrRemove;
use crate::models::organize::{DeletePairInput, DeleteResult, NoTrashReason, OrganizeErrorKind};
use crate::models::photo::PhotoSource;
use crate::os::trash_support::no_trash_reason;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use trash::os_limited;

/// Every test holds this from its first line: the Recycle Bin is shared, and
/// listing it fails when another test purges an item meanwhile. So are free
/// drive letters.
static WINDOWS: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A Shell call that takes this long is waiting for an answer to a dialog
const DIALOG_TIMEOUT: Duration = Duration::from_secs(45);

/// A temp folder of photos; purges what it left in the Recycle Bin
struct Photos {
    dir: TempDir,
}

impl Photos {
    fn new() -> Self {
        Self::on(&std::env::temp_dir())
    }

    fn on(root: &Path) -> Self {
        Self {
            dir: tempfile::Builder::new()
                .prefix("sift 照片 ")
                .tempdir_in(root)
                .unwrap(),
        }
    }

    /// A file whose content tells it apart from every other one
    fn file(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, content(name)).unwrap();
        path
    }

    fn pair(&self, stem: &str) -> DeletePairInput {
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        DeletePairInput {
            id: stem.into(),
            jpg_path: text(self.file(&format!("{stem}.JPG"))),
            raw_path: Some(text(self.file(&format!("{stem}.ARW")))),
            source: PhotoSource::Jpg,
            xmp_paths: vec![],
        }
    }

    /// Items that came from this test's own folder. Its random name is enough
    /// to tell, and also finds what was deleted through a network share.
    fn recycled_items(&self) -> Result<Vec<trash::TrashItem>, trash::Error> {
        let items = os_limited::list()?.into_iter();
        Ok(items
            .filter(|item| item.original_parent.file_name() == self.dir.path().file_name())
            .collect())
    }

    /// What this folder's files in the Recycle Bin contain, sorted
    fn recycled(&self) -> Vec<String> {
        let mut contents: Vec<String> = self
            .recycled_items()
            .expect("could not list the Recycle Bin")
            .iter()
            .map(|item| fs::read_to_string(&item.id).expect("unreadable Recycle Bin item"))
            .collect();
        contents.sort();
        contents
    }

    fn assert_untouched(&self, name: &str) {
        let folder = self.dir.path();
        assert!(folder.is_dir(), "{folder:?} itself cannot be reached");
        assert_eq!(
            fs::read_to_string(folder.join(name)).ok(),
            Some(content(name)),
            "{name} is not in its folder; the Recycle Bin has {:?}",
            self.recycled()
        );
    }
}

impl Drop for Photos {
    fn drop(&mut self) {
        if let Err(e) = self.recycled_items().and_then(os_limited::purge_all) {
            eprintln!("could not purge the test's Recycle Bin items: {e}");
        }
    }
}

fn content(name: &str) -> String {
    format!("synthetic photo {name}")
}

/// Fail instead of hanging when the Shell opens a dialog nobody can answer
fn without_dialog<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(run()).ok());
    receiver
        .recv_timeout(DIALOG_TIMEOUT)
        .expect("the Shell did not return: it is asking in a dialog")
}

fn delete_with_system_trash(pairs: &[DeletePairInput]) -> DeleteResult {
    let pairs = pairs.to_vec();
    without_dialog(move || {
        delete_pairs(
            &pairs,
            Path::new(r"C:\no-preview-cache"),
            &mut SystemTrash,
            &mut |_| {},
        )
    })
}

fn is_github_runner() -> bool {
    let is_runner = std::env::var_os("GITHUB_ACTIONS").is_some();
    if !is_runner {
        eprintln!("skipped: needs an elevated process, runs on GitHub's runners only");
    }
    is_runner
}

fn run(command: &mut Command) -> String {
    try_run(command).unwrap()
}

fn try_run(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(format!("{command:?}: {output:?}")),
    }
}

/// For `Drop`: a second panic would abort the run and lose every result
fn clean_up(result: Result<String, String>) {
    if let Err(e) = result {
        eprintln!("could not clean up: {e}");
    }
}

/// `path` through the drive's administrative share, e.g. `\\localhost\C$\...`
fn through_share(path: &Path) -> PathBuf {
    let text = path.to_str().unwrap();
    let (drive, rest) = text.split_once(r":\").expect("a path on a drive");
    let shared = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    assert!(shared.exists(), "{shared:?} cannot be reached");
    shared
}

/// A freshly formatted virtual disk. Windows reports it as a fixed disk.
struct VirtualDisk {
    root: PathBuf,
    vhd: PathBuf,
    dir: TempDir,
}

impl VirtualDisk {
    fn new(filesystem: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let vhd = dir.path().join("sift-test.vhd");
        let letter = ('G'..='Z')
            .rev()
            .find(|letter| !Path::new(&format!(r"{letter}:\")).exists())
            .expect("no free drive letter");
        let disk = Self {
            root: PathBuf::from(format!(r"{letter}:\")),
            vhd,
            dir,
        };
        disk.diskpart(&format!(
            "create vdisk file=\"{vhd}\" maximum=300 type=expandable\n\
             select vdisk file=\"{vhd}\"\n\
             attach vdisk\n\
             convert mbr\n\
             create partition primary\n\
             format fs={filesystem} quick label=SIFTTEST\n\
             assign letter={letter}\n",
            vhd = disk.vhd.display()
        ))
        .unwrap();
        assert!(disk.root.exists(), "{:?} was not mounted", disk.root);
        disk
    }

    fn diskpart(&self, script: &str) -> Result<String, String> {
        let file = self.dir.path().join("diskpart.txt");
        fs::write(&file, script).map_err(|e| e.to_string())?;
        try_run(Command::new("diskpart").arg("/s").arg(&file))
    }

    /// Turn on "Don't move files to the Recycle Bin. Remove files
    /// immediately when deleted" for this disk, as its Properties dialog does
    fn turn_off_recycle_bin(&self) -> RegistryKey {
        let volume = run(Command::new("mountvol").arg(&self.root).arg("/L"));
        let start = volume.find('{').expect("no volume GUID");
        let end = volume.find('}').expect("no volume GUID");
        let key = RegistryKey(format!(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}",
            &volume[start..=end]
        ));
        for (name, value) in [("MaxCapacity", "50"), ("NukeOnDelete", "1")] {
            run(Command::new("reg").args(["add", &key.0, "/v", name]).args([
                "/t",
                "REG_DWORD",
                "/d",
                value,
                "/f",
            ]));
        }
        key
    }
}

impl Drop for VirtualDisk {
    fn drop(&mut self) {
        if !self.root.exists() {
            eprintln!("{:?} was gone before it was detached", self.root);
        }
        clean_up(self.diskpart(&format!(
            "select vdisk file=\"{}\"\ndetach vdisk\n",
            self.vhd.display()
        )));
    }
}

/// Settings of a test's own virtual disk, deleted afterwards
struct RegistryKey(String);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        clean_up(try_run(Command::new("reg").args(["delete", &self.0, "/f"])));
    }
}

#[test]
fn recycles_every_file_of_every_pair_with_its_content() {
    let _serial = one_at_a_time();
    let photos = Photos::new();
    let pairs = [photos.pair("DSC00001"), photos.pair("婚礼 2026.09 (1)")];

    let result = delete_with_system_trash(&pairs);

    assert_eq!(result.trashed, ["DSC00001", "婚礼 2026.09 (1)"]);
    assert!(result.failed.is_empty(), "{:?}", result.failed);
    for pair in &pairs {
        assert!(!Path::new(&pair.jpg_path).exists());
        assert!(!Path::new(pair.raw_path.as_ref().unwrap()).exists());
    }
    assert_eq!(
        photos.recycled(),
        [
            content("DSC00001.ARW"),
            content("DSC00001.JPG"),
            content("婚礼 2026.09 (1).ARW"),
            content("婚礼 2026.09 (1).JPG"),
        ]
    );
}

#[test]
fn a_file_in_use_only_fails_its_own_pair_and_can_be_deleted_later() {
    let _serial = one_at_a_time();
    let photos = Photos::new();
    let pairs = [photos.pair("A"), photos.pair("B"), photos.pair("C")];
    let raw_in_use = pairs[1].raw_path.clone().unwrap();
    let lock = File::options()
        .read(true)
        .share_mode(0)
        .open(&raw_in_use)
        .unwrap();

    let result = delete_with_system_trash(&pairs);
    drop(lock);

    assert_eq!(result.trashed, ["A", "C"]);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].id, "B");
    assert_eq!(
        result.failed[0].error.path.as_deref(),
        Some(raw_in_use.as_str())
    );
    photos.assert_untouched("B.ARW");

    let retried = delete_with_system_trash(&pairs[1..2]);

    assert_eq!(retried.trashed, ["B"]);
    assert_eq!(photos.recycled().len(), 6, "every file is recoverable");
}

/// The file is sparse: 1 TiB long, next to nothing on disk.
#[test]
fn a_file_too_large_for_the_recycle_bin_stays_and_the_others_are_recycled() {
    let _serial = one_at_a_time();
    const TOO_LARGE: u64 = 1 << 40;
    let photos = Photos::new();
    let pairs = [photos.pair("A"), photos.pair("B"), photos.pair("C")];
    let raw = PathBuf::from(pairs[1].raw_path.clone().unwrap());
    run(Command::new("fsutil").args(["sparse", "setflag"]).arg(&raw));
    let file = File::options().write(true).open(&raw).unwrap();
    file.set_len(TOO_LARGE).unwrap();
    drop(file);

    let result = delete_with_system_trash(&pairs);

    assert_eq!(fs::metadata(&raw).map(|m| m.len()).ok(), Some(TOO_LARGE));
    let mut start = vec![0; content("B.ARW").len()];
    File::open(&raw).unwrap().read_exact(&mut start).unwrap();
    assert_eq!(start, content("B.ARW").into_bytes());
    assert_eq!(result.trashed, ["A", "C"]);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].id, "B");
    assert_eq!(photos.recycled().len(), 5, "all but the large RAW");
}

/// What happens if `no_trash_reason` ever misses a network share
#[test]
fn a_file_on_an_undetected_network_share_stays() {
    let _serial = one_at_a_time();
    if !is_github_runner() {
        return;
    }
    let photos = Photos::new();
    let shared = through_share(&photos.file("IMG_1.ARW"));

    let result = without_dialog(move || SystemTrash.trash_one(&shared));

    photos.assert_untouched("IMG_1.ARW");
    let error = result.expect_err("reported as deleted");
    assert!(error.detail.contains("IMG_1.ARW"), "{}", error.detail);
}

#[test]
fn a_network_share_is_detected_and_needs_confirmation() {
    let _serial = one_at_a_time();
    if !is_github_runner() {
        return;
    }
    let photos = Photos::new();
    let shared = through_share(&photos.file("IMG_1.ARW"));
    assert_eq!(
        no_trash_reason(shared.parent().unwrap()),
        Some(NoTrashReason::NetworkVolume)
    );

    let refused = TrashOrRemove::new(SystemTrash, false, no_trash_reason).trash_one(&shared);

    assert_eq!(
        refused.unwrap_err().kind,
        OrganizeErrorKind::TrashUnsupported
    );
    photos.assert_untouched("IMG_1.ARW");

    TrashOrRemove::new(SystemTrash, true, no_trash_reason)
        .trash_one(&shared)
        .unwrap();

    assert!(!shared.exists(), "permanent deletion was confirmed");
}

/// A virtual disk counts as fixed, so this is not an SD card in a reader:
/// Windows keeps a Recycle Bin here, and `no_trash_reason` must say so.
#[test]
fn fixed_fat32_and_exfat_disks_have_a_recycle_bin() {
    let _serial = one_at_a_time();
    if !is_github_runner() {
        return;
    }
    for filesystem in ["fat32", "exfat"] {
        let disk = VirtualDisk::new(filesystem);
        let photos = Photos::on(&disk.root);
        let file = photos.file("IMG_1.ARW");
        assert_eq!(no_trash_reason(photos.dir.path()), None, "{filesystem}");

        let path = file.clone();
        let result = without_dialog(move || SystemTrash.trash_one(&path));

        assert!(result.is_ok(), "{filesystem}: {result:?}");
        assert!(!file.exists(), "{filesystem}");
        assert_eq!(photos.recycled(), [content("IMG_1.ARW")], "{filesystem}");
    }
}

#[test]
fn a_disk_whose_recycle_bin_is_turned_off_keeps_the_file() {
    let _serial = one_at_a_time();
    if !is_github_runner() {
        return;
    }
    let disk = VirtualDisk::new("ntfs");
    let _setting = disk.turn_off_recycle_bin();
    let photos = Photos::on(&disk.root);
    let file = photos.file("IMG_1.ARW");

    let result = without_dialog(move || SystemTrash.trash_one(&file));

    photos.assert_untouched("IMG_1.ARW");
    assert!(result.is_err(), "reported as deleted");
}
