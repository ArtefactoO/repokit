use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn linked_checkout(repo: &Repo, parent: &Repo, hooks_path: &str) -> Repo {
    repo.file(".repokit.toml", CONFIG);
    repo.file("src/main.ts", "export const Before = 1;\n");
    repo.commit();
    repo.git(&["config", "--local", "extensions.worktreeConfig", "true"]);

    let path = parent.0.join("linked");
    repo.git(&["worktree", "add", "-qb", "linked", path.to_str().unwrap()]);
    let linked = Repo(path);
    linked.git(&["config", "--worktree", "core.hooksPath", hooks_path]);
    linked
}

fn worktree_config(repo: &Repo) -> PathBuf {
    PathBuf::from(repo.git(&["rev-parse", "--absolute-git-dir"])).join("config.worktree")
}

#[test]
fn shared_hooks_path_from_include_is_protected_and_checked_after_force() {
    for (name, include_first) in [("before", true), ("after", false)] {
        let repo = Repo::new(&format!("v054-hook-shared-include-{name}"));
        let parent = Repo::new(&format!("v054-hook-include-worktree-{name}"));
        let linked = linked_checkout(&repo, &parent, ".githooks");

        // With a direct key in [core], Git updates that key in place.
        if !include_first {
            repo.git(&["config", "--local", "core.hooksPath", ".direct"]);
        }
        let shared_config = repo.0.join(".git/config");
        let existing = fs::read_to_string(&shared_config).unwrap();
        let include = "[include]\n\tpath = common-settings\n";
        let shared = if include_first {
            format!("{include}{existing}")
        } else {
            format!("{existing}{include}")
        };
        fs::write(&shared_config, &shared).unwrap();
        repo.file(".git/common-settings", "[core]\n\thooksPath = .custom\n");
        repo.file(".custom/pre-commit", "#!/bin/sh\necho CUSTOM >&2\nexit 1\n");
        fs::set_permissions(
            repo.0.join(".custom/pre-commit"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        repo.file("src/main.ts", "export const After = 1;\n");
        repo.git(&["add", "src/main.ts"]);

        let override_file = worktree_config(&linked);
        let before = fs::read(&override_file).unwrap();
        failed(commit(&repo), "CUSTOM");
        failed(
            linked.repokit(&["install-hooks"]),
            "core.hooksPath already points elsewhere",
        );
        assert_eq!(fs::read_to_string(&shared_config).unwrap(), shared);
        assert_eq!(fs::read(&override_file).unwrap(), before);
        assert!(!linked.0.join(".githooks").exists());
        failed(commit(&repo), "CUSTOM");

        if include_first {
            succeeded(linked.repokit(&["install-hooks", "--force"]));
            assert_eq!(
                repo.git(&["config", "--local", "--includes", "--get", "core.hooksPath"]),
                ".githooks"
            );
        } else {
            failed(
                linked.repokit(&["install-hooks", "--force"]),
                "shared core.hooksPath is still overridden",
            );
            assert_eq!(
                repo.git(&["config", "--local", "--includes", "--get", "core.hooksPath"]),
                ".custom"
            );
            assert_eq!(fs::read(&override_file).unwrap(), before);
            assert!(!linked.0.join(".githooks").exists());
            failed(commit(&repo), "CUSTOM");
        }
    }
}

#[test]
fn locked_shared_config_preserves_worktree_hook_and_override() {
    let repo = Repo::new("v054-hooks-locked");
    let parent = Repo::new("v054-hooks-locked-worktree");
    let linked = linked_checkout(&repo, &parent, ".worktree-hooks");
    linked.file(".githooks/pre-commit", "#!/bin/sh\necho manual\n");
    let hook = linked.0.join(".githooks/pre-commit");
    let override_file = worktree_config(&linked);
    let existing = fs::read(&override_file).unwrap();
    let shared = fs::read(repo.0.join(".git/config")).unwrap();
    repo.file(".git/config.lock", "");

    failed(
        linked.repokit(&["install-hooks", "--force"]),
        "could not lock config file",
    );
    assert_eq!(fs::read(repo.0.join(".git/config")).unwrap(), shared);
    assert_eq!(fs::read(&override_file).unwrap(), existing);
    assert_eq!(
        fs::read_to_string(&hook).unwrap(),
        "#!/bin/sh\necho manual\n"
    );
}

#[test]
fn sync_hook_rejects_an_editor_write_and_stages_only_generated_bytes() {
    let repo = Repo::new("v054-hooks-race");
    let map = "docs/CODEMAP.md";
    repo.file(".repokit.toml", &format!("{CONFIG}\nonly_changed = true\n"));
    repo.file("src/main.ts", "export const Before = 1;\n");
    repo.file("unrelated.txt", "original\n");
    succeeded(repo.repokit(&["sync"]));
    let map_path = repo.0.join(map);
    let original = fs::read(&map_path).unwrap();
    fs::set_permissions(&map_path, fs::Permissions::from_mode(0o755)).unwrap();
    let head = repo.commit();
    repo.file("unrelated.txt", "uncommitted\n");
    repo.file("src/main.ts", "export const After = 1;\n");
    repo.git(&["add", "src/main.ts"]);
    let index = repo.git(&["ls-files", "--stage"]);

    // only_changed calls ls-files after the map has been written.
    repo.file("tool-bin/git", r#"#!/bin/sh
if { [ "$REPOKIT_TEST_EDIT_STEP" = lint ] && [ "$1 $2 $3 $4" = "ls-files -z --others --exclude-standard" ]; } ||
   { [ "$REPOKIT_TEST_EDIT_STEP" = hash ] && [ "$1" = hash-object ]; }; then
    printf '%s\n' '# Draft from editor' > docs/CODEMAP.md
fi
PATH="$REPOKIT_TEST_REAL_PATH" exec git "$@"
"#);
    let bin = repo.0.join("tool-bin");
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let real_path = std::env::var_os("PATH").unwrap();
    let shim_path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&real_path)))
            .unwrap();
    let sync_hook = |step: &str| {
        repo.command(env!("CARGO_BIN_EXE_repokit"))
            .env("PATH", &shim_path)
            .env("REPOKIT_TEST_REAL_PATH", &real_path)
            .env("REPOKIT_TEST_EDIT_STEP", step)
            .args(["hook-pre-commit", "--sync"])
            .output()
            .unwrap()
    };
    failed(sync_hook("lint"), "changed during checks");
    assert_eq!(
        fs::read_to_string(&map_path).unwrap(),
        "# Draft from editor\n"
    );
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);

    fs::write(&map_path, original).unwrap();
    succeeded(repo.repokit(&["sync"]));
    let expected = fs::read(&map_path).unwrap();
    succeeded(sync_hook("hash"));
    assert_eq!(
        fs::read_to_string(&map_path).unwrap(),
        "# Draft from editor\n"
    );
    assert_eq!(
        repo.git_output(&["show", ":docs/CODEMAP.md"]).stdout,
        expected
    );
    assert!(repo
        .git(&["ls-files", "--stage", map])
        .starts_with("100755 "));
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        "docs/CODEMAP.md\nsrc/main.ts"
    );

    // Commit the already verified index and compare the stored object byte for byte.
    repo.git(&["commit", "-qm", "staged map"]);
    assert_eq!(
        repo.git_output(&["show", "HEAD:docs/CODEMAP.md"]).stdout,
        expected
    );
    assert_eq!(
        repo.git(&["diff", "--name-only", &head, "HEAD"]),
        "docs/CODEMAP.md\nsrc/main.ts"
    );
}
