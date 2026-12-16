use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bolt-tree-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn select(tree: &Tree, sources: &[&str]) -> Result<Vec<Item>> {
    let sources: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
    tree.select(&sources, &mut Hashes::none())
}

fn names(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .flat_map(|item| &item.entries)
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn sample(name: &str, ignore: &str) -> (Dir, Tree) {
    let dir = Dir::new(name);
    let root = &dir.0;
    fs::create_dir_all(root.join("d/sub")).unwrap();
    fs::create_dir_all(root.join("skip/in")).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("d/b"), "b").unwrap();
    fs::write(root.join("d/sub/c"), "c").unwrap();
    fs::write(root.join("skip/in/x"), "x").unwrap();
    symlink("b", root.join("d/link")).unwrap();
    symlink("/d", root.join("inside")).unwrap();
    symlink("../../../../../../etc/passwd", root.join("outside")).unwrap();
    let tree = Tree::context(root, Ignore::parse(ignore).unwrap()).unwrap();
    (dir, tree)
}

#[test]
fn sources_follow_links_only_inside_the_context() {
    let (_dir, tree) = sample("links", "");
    let items = select(&tree, &["d", "inside", "d/link"]).unwrap();
    assert!(items[0].directory && items[1].directory && !items[2].directory);
    assert_eq!(names(&items[..1]), ["", "b", "link", "sub", "sub/c"]);
    assert_eq!(names(&items[1..2]), names(&items[..1]));
    assert_eq!(items[0].entries[2].kind, Type::Symlink);
    assert_eq!(names(&items[2..]), ["link"]);
    assert_eq!(items[2].entries[0].kind, Type::File);
    for missing in ["outside", "nope", "../../etc/passwd", "no*"] {
        assert!(select(&tree, &[missing]).is_err(), "{missing}");
    }
    assert_eq!(names(&select(&tree, &["*.txt"]).unwrap()), ["a.txt"]);
    assert_eq!(names(&select(&tree, &["?/su?/*"]).unwrap()), ["c"]);
}

#[test]
fn ignored_files_are_never_read() {
    let (_dir, tree) = sample("ignore", "skip\n!skip/in/x\n**/b\n");
    let all = names(&select(&tree, &["."]).unwrap());
    assert!(all.contains(&"skip/in/x".into()), "{all:?}");
    assert!(!all.contains(&"d/b".into()));
    // The link's target is hidden, so it does not exist for the build.
    assert!(select(&tree, &["d/link"]).is_err());
    let (_dir, tree) = sample("hidden", "skip");
    assert!(select(&tree, &["skip"]).is_err());
    assert!(!names(&select(&tree, &["."]).unwrap()).contains(&"skip".into()));
}

#[test]
fn digests_change_with_content_mode_and_links_but_not_time() {
    let (dir, tree) = sample("digest", "");
    let path = dir.0.join("d/b");
    let measure = || digest(&select(&tree, &["d"]).unwrap());
    let first = measure();
    let old = std::time::SystemTime::UNIX_EPOCH;
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(measure(), first);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let mode = measure();
    assert_ne!(mode, first);
    fs::write(&path, "B").unwrap();
    let content = measure();
    assert_ne!(content, mode);
    // A link from outside the selection changes nothing, one inside does.
    fs::hard_link(&path, dir.0.join("elsewhere")).unwrap();
    assert_eq!(measure(), content);
    let twin = dir.0.join("d/twin");
    fs::copy(&path, &twin).unwrap();
    let copied = measure();
    fs::remove_file(&twin).unwrap();
    fs::hard_link(&path, &twin).unwrap();
    assert_ne!(measure(), copied);
}

#[test]
fn saved_digests_never_hide_a_change() {
    let (dir, tree) = sample("hashes", "");
    let path = dir.0.join("a.txt");
    let record = dir.0.join("record");
    let sources = ["a.txt".to_string()];
    let content = |hashes: &mut Hashes| {
        tree.select(&sources, hashes).unwrap()[0].entries[0]
            .content
            .clone()
    };
    // Same size, same restored modification time, seconds apart or not.
    let mut seen = Vec::new();
    for text in ["1", "2", "3"] {
        fs::write(&path, text).unwrap();
        let time = std::time::SystemTime::UNIX_EPOCH;
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        let mut hashes = Hashes::load(&record);
        let digest = content(&mut hashes);
        hashes.store().unwrap();
        assert!(!seen.contains(&digest));
        seen.push(digest);
    }
    fs::write(&record, "damaged").unwrap();
    assert_eq!(content(&mut Hashes::load(&record)), seen[2]);
}
