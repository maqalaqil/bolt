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
    tree.select(&sources, &Filter::default(), &mut Hashes::none())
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
        tree.select(&sources, &Filter::default(), hashes).unwrap()[0].entries[0]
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

#[test]
fn bolts_own_contexts_keep_digests_of_new_files() {
    let (dir, tree) = sample("private", "");
    let sources = ["a.txt".to_string()];
    let record = |name: &str, private: bool| {
        let path = dir.0.join(name);
        let mut hashes = Hashes::load(&path).private(private);
        tree.select(&sources, &Filter::default(), &mut hashes)
            .unwrap();
        hashes.store().unwrap();
        path.exists()
    };
    // a.txt was written just now: a scan of the user's directory keeps no
    // digest of it, a context that only Bolt writes does.
    assert!(!record("user", false));
    assert!(record("own", true));
    let mut hashes = Hashes::load(&dir.0.join("own"));
    let entries = &tree
        .select(&sources, &Filter::default(), &mut hashes)
        .unwrap()[0]
        .entries;
    let mut digest = Hasher::new();
    digest.update(b"a");
    assert_eq!(entries[0].content, digest.bytes().to_vec());
}

#[test]
fn parents_and_exclusions_follow_docker() {
    let dir = Dir::new("parents");
    for path in [
        "top.txt",
        "top.md",
        "src/one.txt",
        "src/one.md",
        "src/a/two.txt",
        "src/a/two.md",
        "src/a/b/three.txt",
        "src/c/a/b/four.md",
    ] {
        let path = dir.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    symlink("src/a", dir.0.join("way")).unwrap();
    let tree = Tree::context(&dir.0, Ignore::parse("src/c/a/b/no").unwrap()).unwrap();
    let find = |parents: bool, exclude: &[&str], sources: &[&str]| -> Result<String> {
        let list = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let filter = Filter {
            parents,
            exclude: Ignore::patterns(&list(exclude))?,
        };
        let items = tree.select(&list(sources), &filter, &mut Hashes::none())?;
        Ok(names(&items).join(" "))
    };
    for (exclude, sources, expected) in [
        (&["*.txt"][..], &["src/a"][..], " b b/three.txt two.md"),
        (&["**/*.txt"], &["src/a"], " b two.md"),
        (
            &["a"],
            &["src"],
            " c c/a c/a/b c/a/b/four.md one.md one.txt",
        ),
        (
            &["src/a", "c"],
            &["src"],
            " a a/b a/b/three.txt a/two.md a/two.txt one.md one.txt",
        ),
        (
            &["a/**", "!a/b", "c", "one.*"],
            &["src"],
            " a a/b a/b/three.txt",
        ),
        (&["/two.txt", "./two.md", "b/"], &["src/a"], " two.txt"),
        // A file that is a source itself is never left out.
        (&["*.txt"], &["top.*"], "top.md top.txt"),
    ] {
        let found = find(false, exclude, sources).unwrap();
        assert_eq!(found, expected, "{exclude:?} {sources:?}");
    }
    for (exclude, sources, expected) in [
        (
            &[][..],
            &["src/a/two.txt", "top.txt"][..],
            "src src/a src/a/two.txt top.txt",
        ),
        (
            &[],
            &["src/a/b/", "/src/a/two.md"],
            "src src/a src/a/b src/a/b/three.txt src/a/two.md",
        ),
        (&[], &["./src/./a/two.txt"], "a a/two.txt"),
        (&[], &["src/a/./b"], "b b/three.txt"),
        (
            &[],
            &["**/*.txt"],
            "src src/a src/a/b src/a/b/three.txt src/a/two.txt src/one.txt top.txt",
        ),
        (
            &[],
            &["src/**/b"],
            "src src/a src/a/b src/a/b/three.txt src/c src/c/a src/c/a/b src/c/a/b/four.md",
        ),
        (&[], &["src/a/*.txt"], "src src/a src/a/two.txt"),
        (&[], &["nothing/*.txt", "way"], "way"),
        (
            &["**/*.md", "src/c"],
            &["src"],
            "src src/a src/a/b src/a/b/three.txt src/a/two.txt src/one.txt",
        ),
        (
            &["*.txt"],
            &["src/a/b"],
            "src src/a src/a/b src/a/b/three.txt",
        ),
    ] {
        let found = find(true, exclude, sources).unwrap();
        assert_eq!(found, expected, "{exclude:?} {sources:?}");
    }
    for missing in ["nothing", "way/two.txt", "."] {
        assert!(find(true, &[], &[missing]).is_err(), "{missing}");
    }
}
