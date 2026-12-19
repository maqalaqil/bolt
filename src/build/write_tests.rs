use super::{super::hashes::Hashes, super::ignore::Ignore, super::tree::Filter, *};
use std::path::PathBuf;
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt},
};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-write-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("ctx")).unwrap();
        fs::create_dir_all(path.join("out/root")).unwrap();
        Self(path)
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    // Tests run as an ordinary user, who can only give files to itself.
    fn copy(&self, add: bool, sources: &[&str], target: &str) -> Result<()> {
        self.copy_as(add, sources, target, None)
    }

    fn copy_as(
        &self,
        add: bool,
        sources: &[&str],
        target: &str,
        chmod: Option<&str>,
    ) -> Result<()> {
        let tree = Tree::context(&self.path("ctx"), Ignore::default())?;
        let copy = Copy {
            add,
            sources: sources.iter().map(|s| s.to_string()).collect(),
            target: target.into(),
            ..Copy::default()
        };
        let items = tree.select(&copy.sources, &Filter::default(), &mut Hashes::none())?;
        let root = File::open(self.path("out/root"))?;
        let meta = root.metadata()?;
        let mut writer = Writer::new(&root, None, chmod)?;
        writer.owner = Some(Owner {
            uid: meta.uid(),
            gid: meta.gid(),
        });
        writer.copy(&copy, &[part(&tree, items, add)])
    }
}

fn part(tree: &Tree, items: Vec<Item>, unpack: bool) -> Part<'_> {
    Part {
        tree,
        items,
        unpack,
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn targets_cannot_leave_the_stage() {
    let dir = Dir::new("escape");
    fs::write(dir.path("ctx/f"), "new").unwrap();
    fs::write(dir.path("out/victim"), "old").unwrap();
    symlink("../..", dir.path("out/root/up")).unwrap();
    symlink("../victim", dir.path("out/root/file")).unwrap();
    dir.copy(false, &["f"], "/up/victim").unwrap();
    dir.copy(false, &["f"], "/file").unwrap();
    assert_eq!(fs::read_to_string(dir.path("out/victim")).unwrap(), "old");
    assert_eq!(
        fs::read_to_string(dir.path("out/root/victim")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(dir.path("out/root/file")).unwrap(),
        "new"
    );
}

#[test]
fn modes_and_times_of_a_linked_destination_stay_inside() {
    let dir = Dir::new("linked");
    fs::create_dir(dir.path("ctx/d")).unwrap();
    fs::write(dir.path("ctx/d/f"), "").unwrap();
    let outside = dir.path("out/victim");
    let inside = dir
        .path("out/root")
        .join(outside.strip_prefix("/").unwrap());
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(&inside).unwrap();
    symlink(&outside, dir.path("out/root/link")).unwrap();
    let before = fs::metadata(&outside).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    dir.copy_as(false, &["d"], "/link", Some("711")).unwrap();
    let after = fs::metadata(&outside).unwrap();
    assert_eq!(after.mode(), before.mode());
    assert_eq!(
        (after.ctime(), after.ctime_nsec()),
        (before.ctime(), before.ctime_nsec())
    );
    let source = fs::metadata(dir.path("ctx/d")).unwrap();
    let inside = fs::metadata(inside).unwrap();
    assert_eq!(inside.mode() & 0o777, 0o711);
    assert_eq!(inside.mtime_nsec(), source.mtime_nsec());
    assert!(fs::symlink_metadata(dir.path("out/root/link"))
        .unwrap()
        .is_symlink());
}

#[test]
fn files_links_and_directories_are_copied() {
    let dir = Dir::new("kinds");
    fs::create_dir_all(dir.path("ctx/d/sub")).unwrap();
    fs::write(dir.path("ctx/d/a"), "a").unwrap();
    fs::hard_link(dir.path("ctx/d/a"), dir.path("ctx/d/sub/b")).unwrap();
    symlink("a", dir.path("ctx/d/link")).unwrap();
    dir.copy(false, &["d"], "/x/y").unwrap();
    let a = fs::metadata(dir.path("out/root/x/y/a")).unwrap();
    let b = fs::metadata(dir.path("out/root/x/y/sub/b")).unwrap();
    assert_eq!((a.ino(), a.nlink()), (b.ino(), 2));
    assert_eq!(
        fs::read_link(dir.path("out/root/x/y/link")).unwrap(),
        Path::new("a")
    );
    let source = fs::metadata(dir.path("ctx/d/a")).unwrap();
    assert_eq!(a.mtime_nsec(), source.mtime_nsec());
    // An existing directory receives a single file.
    dir.copy(false, &["d/a"], "/x").unwrap();
    assert!(dir.path("out/root/x/a").is_file());
    assert!(dir.copy(false, &["d/a"], "/x/a/b").is_err());
    fs::create_dir(dir.path("out/root/x/d")).unwrap();
    fs::write(dir.path("ctx/x"), "x").unwrap();
    fs::create_dir(dir.path("out/root/x/x")).unwrap();
    assert!(dir.copy(false, &["x"], "/x/").is_err());
}

#[test]
fn archives_unpack_only_below_the_target() {
    let dir = Dir::new("archive");
    let pack = |name: &str| {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o640);
        header.set_size(2);
        header.set_mtime(5);
        header.set_uid(0);
        header.set_gid(0);
        let bytes = name.as_bytes();
        header.as_mut_bytes()[..bytes.len()].copy_from_slice(bytes);
        header.set_cksum();
        builder.append(&header, &b"hi"[..]).unwrap();
        builder.into_inner().unwrap()
    };
    fs::write(dir.path("ctx/good.tar"), pack("t/x")).unwrap();
    fs::write(dir.path("ctx/bad.tar"), pack("../x")).unwrap();
    fs::write(dir.path("ctx/text"), "no archive").unwrap();
    dir.copy(true, &["good.tar"], "/a").unwrap();
    let meta = fs::metadata(dir.path("out/root/a/t/x")).unwrap();
    assert_eq!((meta.mode() & 0o7777, meta.mtime()), (0o640, 5));
    assert!(dir.copy(true, &["bad.tar"], "/a").is_err());
    assert!(!dir.path("out/root/x").exists());
    dir.copy(true, &["text"], "/a/").unwrap();
    assert!(dir.path("out/root/a/text").is_file());
    dir.copy(false, &["good.tar"], "/a/").unwrap();
    assert!(dir.path("out/root/a/good.tar").is_file());
}

#[test]
fn many_files_are_written_by_several_threads_with_their_own_attributes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("many");
    let count = PARALLEL_FILES * 4;
    for i in 0..count {
        let place = dir.path(&format!("ctx/d/s{}/f{i}", i % 7));
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::write(&place, i.to_string().repeat(i % 50 + 1)).unwrap();
        let mode = [0o600, 0o644, 0o755, 0o4711][i % 4];
        fs::set_permissions(&place, fs::Permissions::from_mode(mode)).unwrap();
    }
    fs::set_permissions(dir.path("ctx/d/s3"), fs::Permissions::from_mode(0o750)).unwrap();
    // A hard link and a symlink between them keep their order.
    fs::hard_link(dir.path("ctx/d/s0/f0"), dir.path("ctx/d/s1/hard")).unwrap();
    symlink("../s0/f0", dir.path("ctx/d/s2/soft")).unwrap();
    dir.copy(false, &["d"], "/x").unwrap();
    for i in 0..count {
        let name = format!("d/s{}/f{i}", i % 7);
        let (from, to) = (
            dir.path(&format!("ctx/{name}")),
            dir.path(&format!("out/root/x/{}", &name[2..])),
        );
        assert_eq!(fs::read(&from).unwrap(), fs::read(&to).unwrap(), "{name}");
        let (a, b) = (fs::metadata(&from).unwrap(), fs::metadata(&to).unwrap());
        assert_eq!(a.mode(), b.mode(), "{name}");
        assert_eq!(
            (a.mtime(), a.mtime_nsec()),
            (b.mtime(), b.mtime_nsec()),
            "{name}"
        );
    }
    let (s3, copied) = (
        fs::metadata(dir.path("ctx/d/s3")).unwrap(),
        fs::metadata(dir.path("out/root/x/s3")).unwrap(),
    );
    assert_eq!(copied.mode() & 0o7777, 0o750);
    assert_eq!(copied.mtime_nsec(), s3.mtime_nsec());
    let hard = fs::metadata(dir.path("out/root/x/s1/hard")).unwrap();
    assert_eq!(
        hard.ino(),
        fs::metadata(dir.path("out/root/x/s0/f0")).unwrap().ino()
    );
    assert!(dir.path("out/root/x/s2/soft").is_file());
    // A file that cannot be written stops the copy with its name.
    fs::remove_dir_all(dir.path("out/root/x")).unwrap();
    fs::create_dir_all(dir.path("out/root/x/s4/f4")).unwrap();
    let error = dir.copy(false, &["d"], "/x").unwrap_err();
    assert!(format!("{error:#}").contains("/x/s4/f4"), "{error:#}");
}

#[test]
fn a_file_that_changes_after_the_scan_is_an_error() {
    let dir = Dir::new("race");
    fs::write(dir.path("ctx/f"), "old").unwrap();
    let tree = Tree::context(&dir.path("ctx"), Ignore::default()).unwrap();
    let items = tree
        .select(&["f".into()], &Filter::default(), &mut Hashes::none())
        .unwrap();
    fs::write(dir.path("ctx/f"), "longer").unwrap();
    let root = File::open(dir.path("out/root")).unwrap();
    let copy = Copy {
        sources: vec!["f".into()],
        target: "/f".into(),
        ..Copy::default()
    };
    let error = Writer::new(&root, None, None)
        .unwrap()
        .copy(&copy, &[part(&tree, items, false)])
        .unwrap_err();
    assert!(format!("{error:#}").contains("changed during"), "{error:#}");
}

#[test]
fn chmod_covers_created_parents_but_not_archives() {
    let dir = Dir::new("chmod");
    fs::write(dir.path("ctx/f"), "f").unwrap();
    fs::create_dir(dir.path("out/root/old")).unwrap();
    let mode = |path: &str| fs::metadata(dir.path(path)).unwrap().mode() & 0o7777;
    let before = mode("out/root/old");
    let tree = Tree::context(&dir.path("ctx"), Ignore::default()).unwrap();
    let items = tree
        .select(&["f".into()], &Filter::default(), &mut Hashes::none())
        .unwrap();
    let root = File::open(dir.path("out/root")).unwrap();
    let copy = Copy {
        sources: vec!["f".into()],
        target: "/old/a/b/f".into(),
        ..Copy::default()
    };
    let mut writer = Writer::new(&root, None, Some("0710")).unwrap();
    writer.owner = Some(Owner {
        uid: root.metadata().unwrap().uid(),
        gid: root.metadata().unwrap().gid(),
    });
    writer.copy(&copy, &[part(&tree, items, false)]).unwrap();
    assert_eq!(mode("out/root/old"), before);
    for path in ["a", "a/b", "a/b/f"] {
        assert_eq!(mode(&format!("out/root/old/{path}")), 0o710, "{path}");
    }

    let mut header = tar::Header::new_gnu();
    header.set_mode(0o640);
    header.set_size(0);
    header.set_mtime(5);
    header.set_uid(0);
    header.set_gid(0);
    header.set_path("t/x").unwrap();
    header.set_cksum();
    let mut builder = tar::Builder::new(Vec::new());
    builder.append(&header, &b""[..]).unwrap();
    let archive = builder.into_inner().unwrap();
    writer.extract(&archive[..], OsStr::new("new")).unwrap();
    assert_eq!(mode("out/root/new/t/x"), 0o640);
    assert_ne!(mode("out/root/new"), 0o710);
    assert_eq!(writer.mode, Some(Mode::Fixed(0o710)));
}
