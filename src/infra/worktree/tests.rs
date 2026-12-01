use super::*;
use std::os::unix::fs::DirBuilderExt;

static NO: AtomicBool = AtomicBool::new(false);

fn run(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
}

#[test]
fn a_mirror_shows_uncommitted_work_and_is_removed_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    fs::write(repo.join("a.txt"), "one\n").unwrap();
    fs::write(repo.join("gone.txt"), "x\n").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-qm", "init"]);

    assert!(
        sync(&data, &repo, "codex", Path::new(""), &NO).is_ok(),
        "first sync creates the mirror"
    );
    // The writer's uncommitted work: an edit, a deletion, a new file with a space, a
    // symlink, and an ignored build folder that must not be copied.
    fs::write(repo.join("a.txt"), "two\n").unwrap();
    fs::remove_file(repo.join("gone.txt")).unwrap();
    fs::write(repo.join("new file.txt"), "new\n").unwrap();
    std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
    fs::create_dir(repo.join("target")).unwrap();
    fs::write(repo.join("target/out"), "bin").unwrap();
    // A force-added ignored file comes over staged, and a second sync doesn't trip on it.
    fs::write(repo.join("target/forced"), "f").unwrap();
    run(&repo, &["add", "-f", "target/forced"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(mirror.join("target/forced").exists());
    run(&repo, &["rm", "-q", "--cached", "target/forced"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(
        !mirror.join("target/forced").exists(),
        "unstaged: gone again"
    );
    // An untracked file the last sync copied is now staged: no conflict.
    fs::write(repo.join("staged.txt"), "s").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    run(&repo, &["add", "staged.txt"]);
    // The writer ignores `build/` without committing it: the mirror's build survives.
    fs::write(repo.join(".gitignore"), "target/\nbuild/\n").unwrap();
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    fs::create_dir(mirror.join("build")).unwrap();
    fs::write(mirror.join("build/out"), "o").unwrap();
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(
        mirror.join("build/out").exists(),
        "the writer's ignore rules apply"
    );
    // Intent-to-add, a staged rename onto a path copied last time, a file replaced by
    // a folder: all come over as in the checkout.
    fs::write(repo.join("intent.txt"), "i").unwrap();
    run(&repo, &["add", "-N", "intent.txt"]);
    fs::write(repo.join("renamed.txt"), "r").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    fs::remove_file(repo.join("renamed.txt")).unwrap();
    run(&repo, &["mv", "staged.txt", "renamed.txt"]);
    run(&repo, &["rm", "-q", "--cached", "a.txt"]);
    fs::remove_file(repo.join("a.txt")).unwrap();
    fs::create_dir(repo.join("a.txt")).unwrap();
    fs::write(repo.join("a.txt/inner"), "two\n").unwrap();
    run(&repo, &["add", "a.txt/inner"]);
    // A copied file the writer deletes and then ignores is gone from the mirror too.
    fs::write(repo.join("note.txt"), "n").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    fs::remove_file(repo.join("note.txt")).unwrap();
    fs::write(repo.join(".gitignore"), "target/\nbuild/\nnote.txt\n").unwrap();
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert_eq!(fs::read_to_string(mirror.join("intent.txt")).unwrap(), "i");
    assert_eq!(fs::read_to_string(mirror.join("renamed.txt")).unwrap(), "s");
    assert!(!mirror.join("staged.txt").exists());
    assert_eq!(
        fs::read_to_string(mirror.join("a.txt/inner")).unwrap(),
        "two\n"
    );
    assert!(!mirror.join("note.txt").exists(), "a stale copy is removed");
    run(&repo, &["rm", "-rq", "--cached", "a.txt"]);
    fs::remove_dir_all(repo.join("a.txt")).unwrap();
    fs::write(repo.join("a.txt"), "two\n").unwrap();
    run(&repo, &["reset", "-q", "--", "a.txt"]);
    run(&repo, &["reset", "-q", "renamed.txt", "staged.txt"]);
    fs::rename(repo.join("renamed.txt"), repo.join("staged.txt")).unwrap();
    run(&repo, &["add", "staged.txt"]);
    // Unstaged: a tracked file replaced by a folder, and a tracked folder replaced by a
    // link to outside the checkout (whose same-named file must not be read).
    fs::create_dir(repo.join("d")).unwrap();
    fs::write(repo.join("d/f"), "tracked").unwrap();
    run(&repo, &["add", "d/f"]);
    run(&repo, &["commit", "-qm", "d"]);
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("f"), "secret").unwrap();
    fs::remove_dir_all(repo.join("d")).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("d")).unwrap();
    fs::remove_file(repo.join("gone.txt")).ok();
    let m = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(
        fs::read_link(m.join("d")).is_ok() || !m.join("d/f").exists(),
        "never the outside file's contents"
    );
    fs::remove_file(repo.join("d")).unwrap();
    run(&repo, &["rm", "-q", "--cached", "d/f"]);
    run(&repo, &["commit", "-qm", "no d"]);
    // An edit hidden by `assume-unchanged`, and an untracked `.gitignore` whose rule
    // keeps the agent's build output across syncs.
    run(&repo, &["update-index", "--assume-unchanged", "a.txt"]);
    fs::create_dir(repo.join("sub")).unwrap();
    fs::write(repo.join("sub/.gitignore"), "cache/\n").unwrap();
    let m = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert_eq!(fs::read_to_string(m.join("a.txt")).unwrap(), "two\n");
    fs::create_dir(m.join("sub/cache")).unwrap();
    fs::write(m.join("sub/cache/x"), "x").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(
        m.join("sub/cache/x").exists(),
        "an untracked ignore file is in force"
    );
    // One the agent wrote, ignoring itself and its output: both go.
    fs::write(m.join("generated.txt"), "g").unwrap();
    fs::create_dir(m.join("own")).unwrap();
    fs::write(m.join("own/.gitignore"), "*\n").unwrap();
    fs::write(m.join("own/kept"), "k").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(
        !m.join("own/kept").exists(),
        "a mirror-only ignore file spares nothing"
    );
    assert!(!m.join("generated.txt").exists());
    // Even one the writer's rules ignore as a file, in a folder it keeps.
    fs::write(repo.join(".git/info/exclude"), "own2/.gitignore\n").unwrap();
    fs::create_dir(m.join("own2")).unwrap();
    fs::write(m.join("own2/.gitignore"), "*\n").unwrap();
    fs::write(m.join("own2/kept"), "k").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert!(!m.join("own2/kept").exists());
    fs::write(repo.join(".git/info/exclude"), "").unwrap();
    run(&repo, &["update-index", "--no-assume-unchanged", "a.txt"]);
    fs::remove_dir_all(repo.join("sub")).unwrap();
    // Something the agent left in the mirror is gone after the next sync.
    fs::write(mirror.join("stray.txt"), "x").unwrap();
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();

    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "two\n");
    assert!(!mirror.join("gone.txt").exists());
    assert_eq!(
        fs::read_to_string(mirror.join("new file.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        fs::read_link(mirror.join("link")).unwrap(),
        Path::new("a.txt")
    );
    assert!(
        !mirror.join("target/out").exists(),
        "ignored files stay behind"
    );
    let sub = sync(&data, &repo, "codex", Path::new("empty/dir"), &NO).unwrap();
    assert!(
        sub.is_dir() && sub.starts_with(&mirror),
        "the launch folder exists"
    );
    assert!(!mirror.join("stray.txt").exists());
    let unstaged = Command::new("git")
        .arg("-C")
        .arg(&mirror)
        .args(["diff", "--name-only"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&unstaged.stdout).contains("a.txt"),
        "an unstaged edit stays unstaged in the mirror"
    );
    assert_eq!(
        fs::read_to_string(repo.join("a.txt")).unwrap(),
        "two\n",
        "the checkout is untouched"
    );

    let found = list(&data, &repo);
    assert_eq!(found.len(), 1);
    let (id, record) = &found[0];
    assert!(size(&record.mirror) > 0);
    remove(id, record).unwrap();
    assert!(!mirror.exists());
    assert!(list(&data, &repo).is_empty());
    let worktrees = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout).lines().count(),
        1,
        "git forgot the mirror too"
    );
}

#[test]
fn a_swapped_in_symlink_or_overlapping_data_folder_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    fs::write(repo.join("a.txt"), "one\n").unwrap();
    fs::write(repo.join(".gitignore"), "out\n").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-qm", "init"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // The agent rewrites the mirror's `.git` pointer: git is never steered by it.
    fs::write(mirror.join(".git"), "gitdir: /nonexistent\n").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    run(&mirror, &["status", "-s"]);
    // A symlink where the launch folder goes is refused, not followed.
    // (Ignored, so `clean` leaves it, as it would a build folder.)
    std::os::unix::fs::symlink(&repo, mirror.join("out")).unwrap();
    let err = sync(&data, &repo, "codex", Path::new("out/x"), &NO).unwrap_err();
    assert!(err.contains("not a folder"), "{err}");
    assert!(!repo.join("x").exists(), "nothing created through the link");
    fs::remove_file(mirror.join("out")).unwrap();
    fs::write(repo.join("a.txt"), "writer's work\n").unwrap();
    fs::remove_dir_all(&mirror).unwrap();
    std::os::unix::fs::symlink(&repo, &mirror).unwrap();
    assert!(sync(&data, &repo, "codex", Path::new(""), &NO).is_err());
    assert_eq!(
        fs::read_to_string(repo.join("a.txt")).unwrap(),
        "writer's work\n",
        "the checkout was not reset"
    );
    let inside = repo.join("data");
    fs::DirBuilder::new().mode(0o700).create(&inside).unwrap();
    let err = sync(&inside, &repo, "codex", Path::new(""), &NO).unwrap_err();
    assert!(err.contains("overlap"), "{err}");
}

#[test]
fn a_cancelled_sync_stops_and_a_half_made_mirror_is_cleaned() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let stop = AtomicBool::new(true);
    assert_eq!(
        sync(&data, &repo, "codex", Path::new(""), &stop).unwrap_err(),
        "cancelled"
    );
    // A crash between the record and `worktree add`: a folder git never registered.
    let dir = checkout_dir(&data, &repo);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir.join("codex"))
        .unwrap();
    let record = Record {
        source: repo.clone(),
        mirror: dir.join("codex"),
        folder: None,
    };
    fs::write(dir.join("codex.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    let err = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap_err();
    assert!(err.contains("/worktrees clean"), "{err}");
    let found = list(&data, &repo);
    assert_eq!(found, vec![("codex".to_string(), record.clone())]);
    // Nothing vouches for the folder: left to the owner, then its record goes.
    assert!(remove("codex", &record).is_err());
    assert!(dir.join("codex").exists());
    fs::remove_dir(dir.join("codex")).unwrap();
    remove("codex", &record).unwrap();
    assert!(list(&data, &repo).is_empty());
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // Unstaged: a tracked file replaced by a folder with a new file in it.
    fs::write(repo.join("x"), "x").unwrap();
    run(&repo, &["add", "x"]);
    run(&repo, &["commit", "-qm", "x"]);
    fs::remove_file(repo.join("x")).unwrap();
    fs::create_dir(repo.join("x")).unwrap();
    fs::write(repo.join("x/y"), "y").unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert_eq!(fs::read_to_string(mirror.join("x/y")).unwrap(), "y");
    // Deleted from outside, its registration left: the next sync makes it again.
    fs::remove_dir_all(&mirror).unwrap();
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // Swapped for a link to the owner's own worktree: cleanup drops only the link.
    let owners = tmp.path().join("owners");
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            owners.to_str().unwrap(),
        ],
    );
    fs::write(owners.join("work.txt"), "mine").unwrap();
    fs::remove_dir_all(&mirror).unwrap();
    std::os::unix::fs::symlink(&owners, &mirror).unwrap();
    remove("codex", &record).unwrap();
    assert_eq!(fs::read_to_string(owners.join("work.txt")).unwrap(), "mine");
    assert!(
        owners.join(".git").exists(),
        "the owner's worktree is still registered"
    );
    // Its own registration went with it: a new mirror can be made at the path.
    sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
}

#[test]
fn a_worktree_roundtable_did_not_make_is_never_touched() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // The owner removes it with git and puts a worktree of their own at the path.
    let path = mirror.to_str().unwrap();
    run(&repo, &["worktree", "remove", "-f", "-f", path]);
    run(&repo, &["worktree", "add", "-q", "--detach", path]);
    fs::write(mirror.join("work.txt"), "mine").unwrap();
    let err = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap_err();
    // Refused by the folder identity, or by the missing mark if the inode was reused.
    let _ = err;
    let (id, record) = list(&data, &repo).remove(0);
    assert!(remove(&id, &record).is_err());
    assert_eq!(fs::read_to_string(mirror.join("work.txt")).unwrap(), "mine");
}

#[test]
fn open_beneath_never_follows_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("real")).unwrap();
    fs::write(root.join("real/f"), "in").unwrap();
    fs::create_dir(root.join("outside")).unwrap();
    fs::write(root.join("outside/f"), "out").unwrap();
    std::os::unix::fs::symlink(root.join("outside"), root.join("dir")).unwrap();
    std::os::unix::fs::symlink(root.join("outside/f"), root.join("real/g")).unwrap();
    let mut text = String::new();
    open_beneath(root, Path::new("real/f"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "in");
    assert!(
        open_beneath(root, Path::new("dir/f")).is_err(),
        "a linked folder"
    );
    assert!(
        open_beneath(root, Path::new("real/g")).is_err(),
        "a linked file"
    );
}

#[test]
fn a_moved_mirror_is_never_reset_and_an_orphan_is_cleaned() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // Moved aside by hand, another folder in its place: untouched.
    let aside = tmp.path().join("aside");
    fs::rename(&mirror, &aside).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&mirror).unwrap();
    fs::write(mirror.join("keep.txt"), "k").unwrap();
    let err = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap_err();
    assert!(err.contains("not the folder"), "{err}");
    let (id, record) = list(&data, &repo).remove(0);
    assert!(remove(&id, &record).is_err());
    assert!(mirror.join("keep.txt").exists());
    fs::remove_dir_all(&mirror).unwrap();
    fs::rename(&aside, &mirror).unwrap();
    // The checkout is deleted: its mirror is still listed, and removed.
    fs::remove_dir_all(&repo).unwrap();
    let (id, record) = list(&data, Path::new("/elsewhere")).remove(0);
    remove(&id, &record).unwrap();
    assert!(!mirror.exists());
}

#[test]
fn a_checkout_without_a_commit_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    let err = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap_err();
    assert!(err.contains("no commit yet"), "{err}");
}

#[test]
fn an_intent_to_add_gitignore_protects_the_mirrors_build_output() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("repo")).unwrap();
    let repo = tmp.path().join("repo").canonicalize().unwrap();
    let data = tmp.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    run(&repo, &["init", "-q"]);
    fs::write(repo.join("a.txt"), "one\n").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-qm", "init"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    // The read-only agent builds in its mirror.
    fs::create_dir_all(mirror.join("target")).unwrap();
    fs::write(mirror.join("target/out.o"), "built").unwrap();
    // The writer adds an ignore rule for it, staged with `git add -N` (intent to add).
    fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    run(&repo, &["add", "-N", ".gitignore"]);
    let mirror = sync(&data, &repo, "codex", Path::new(""), &NO).unwrap();
    assert_eq!(
        fs::read_to_string(mirror.join(".gitignore")).unwrap(),
        "target/\n",
        "the rule reaches the mirror"
    );
    assert!(
        mirror.join("target/out.o").exists(),
        "the build output the writer's rules ignore survives the sync"
    );
}
