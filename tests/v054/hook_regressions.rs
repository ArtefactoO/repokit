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
        custom_hook(&repo, ".custom/pre-commit");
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
            assert_eq!(fs::read_to_string(&shared_config).unwrap(), shared);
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

fn custom_hook(repo: &Repo, path: &str) {
    repo.file(path, "#!/bin/sh\necho CUSTOM >&2\nexit 1\n");
    fs::set_permissions(repo.0.join(path), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn failed_hook_write_restores_default_and_custom_hooks_paths() {
    for (name, force, hook) in [
        ("default", false, ".git/hooks/pre-commit"),
        ("custom", true, ".custom/pre-commit"),
    ] {
        let repo = Repo::new(&format!("v054-hook-unwritable-{name}"));
        repo.file(".repokit.toml", CONFIG);
        repo.commit();
        if force {
            repo.git(&["config", "--local", "core.hooksPath", ".custom"]);
        }
        custom_hook(&repo, hook);
        repo.file("src/main.ts", "export const After = 1;\n");
        repo.git(&["add", "src/main.ts"]);
        failed(commit(&repo), "CUSTOM");

        let config = repo.0.join(".git/config");
        let before = fs::read(&config).unwrap();
        let hooks = repo.0.join(".githooks");
        fs::create_dir(&hooks).unwrap();
        fs::set_permissions(&hooks, fs::Permissions::from_mode(0o555)).unwrap();
        let mut args = vec!["install-hooks"];
        if force {
            args.push("--force");
        }
        let result = repo.repokit(&args);
        fs::set_permissions(&hooks, fs::Permissions::from_mode(0o755)).unwrap();

        failed(result, "cannot write .githooks/pre-commit");
        assert_eq!(fs::read(&config).unwrap(), before);
        assert!(!hooks.join("pre-commit").exists());
        failed(commit(&repo), "CUSTOM");
    }
}

#[test]
fn failed_hook_write_restores_shared_and_worktree_config_values() {
    let repo = Repo::new("v054-hook-restore-shared");
    let parent = Repo::new("v054-hook-restore-worktree");
    let linked = linked_checkout(&repo, &parent, ".first");
    linked.git(&["config", "--worktree", "--add", "core.hooksPath", ".custom"]);
    repo.git(&["config", "--local", "--add", "core.hooksPath", ".earlier"]);
    repo.git(&["config", "--local", "--add", "core.hooksPath", ".later"]);
    custom_hook(&linked, ".custom/pre-commit");
    let shared = repo.0.join(".git/config");
    let worktree = worktree_config(&linked);
    let shared_before = fs::read(&shared).unwrap();
    let worktree_before = fs::read(&worktree).unwrap();
    let lock = worktree.with_extension("worktree.lock");
    fs::write(&lock, "busy").unwrap();
    failed(
        linked.repokit(&["install-hooks", "--force"]),
        "could not lock config file",
    );
    assert_eq!(fs::read(&shared).unwrap(), shared_before);
    assert_eq!(fs::read(&worktree).unwrap(), worktree_before);
    assert!(!linked.0.join(".githooks").exists());
    fs::remove_file(lock).unwrap();

    let hooks = linked.0.join(".githooks");
    fs::create_dir(&hooks).unwrap();
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o555)).unwrap();
    let result = linked.repokit(&["install-hooks", "--force"]);
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o755)).unwrap();
    failed(result, "cannot write .githooks/pre-commit");
    assert_eq!(fs::read(&shared).unwrap(), shared_before);
    assert_eq!(fs::read(&worktree).unwrap(), worktree_before);
    linked.file("src/main.ts", "export const After = 1;\n");
    linked.git(&["add", "src/main.ts"]);
    failed(commit(&linked), "CUSTOM");
}

#[test]
fn late_include_rolls_back_a_new_shared_hooks_path() {
    let repo = Repo::new("v054-hook-late-include");
    repo.file(".repokit.toml", CONFIG);
    repo.commit();
    repo.git(&["config", "--local", "include.path", "common-settings"]);
    repo.file(".git/common-settings", "[core]\nhooksPath = .custom\n");
    let path = repo.0.join(".git/config");
    let before = fs::read(&path).unwrap();

    failed(
        repo.repokit(&["install-hooks", "--force"]),
        "shared core.hooksPath is still overridden",
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!repo
        .git_output(&["config", "--local", "--get-all", "core.hooksPath"])
        .status
        .success());
    assert!(!repo.0.join(".githooks").exists());
}

#[test]
fn shared_hook_paths_are_checked_in_other_worktrees() {
    for kind in ["onbranch", "gitdir"] {
        let repo = Repo::new(&format!("v054-hook-{kind}"));
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        let parent = Repo::new(&format!("v054-hook-{kind}-worktree"));
        let linked = linked_checkout(&repo, &parent, ".githooks");
        let condition = match kind {
            "onbranch" => "onbranch:main".to_owned(),
            _ => format!("gitdir:{}", repo.git(&["rev-parse", "--absolute-git-dir"])),
        };
        let shared_config = repo.0.join(".git/config");
        let original = fs::read_to_string(&shared_config).unwrap();
        let shared = format!("[includeIf {condition:?}]\npath = common-settings\n{original}");
        fs::write(&shared_config, &shared).unwrap();
        repo.file(".git/common-settings", "[core]\nhooksPath = .custom\n");
        assert!(!linked
            .git_output(&["config", "--local", "--includes", "--get", "core.hooksPath"])
            .status
            .success());
        custom_hook(&repo, ".custom/pre-commit");
        linked.file(".githooks/pre-commit", "# generated by repokit\n");
        repo.file("src/main.ts", "export const After = 1;\n");
        repo.git(&["add", "src/main.ts"]);
        let override_path = worktree_config(&linked);
        let before = fs::read(&override_path).unwrap();

        failed(commit(&repo), "CUSTOM");
        failed(
            linked
                .command(env!("CARGO_BIN_EXE_repokit"))
                .current_dir(linked.0.join("src"))
                .arg("install-hooks")
                .output()
                .unwrap(),
            "core.hooksPath already points elsewhere in worktree",
        );
        assert_eq!(fs::read_to_string(&shared_config).unwrap(), shared);
        assert_eq!(fs::read(&override_path).unwrap(), before);
        assert_eq!(
            fs::read_to_string(linked.0.join(".githooks/pre-commit")).unwrap(),
            "# generated by repokit\n"
        );
        failed(commit(&repo), "CUSTOM");
    }
}

#[test]
fn installed_sync_hook_rejects_a_replacement_nested_worktree() {
    let repo = Repo::new("v054-hook-replaced-project");
    repo.file("src/app.ts", "export const Outer = 1;\n");
    repo.file("ci.toml", &with_map(CONFIG, "docs/map.md"));
    repo.commit();
    repo.file("service/ci.toml", &with_map(CONFIG, "docs/map.md"));
    let install = ["--config", "service/ci.toml", "install-hooks", "--sync"];
    succeeded(repo.repokit(&install));

    fs::remove_dir_all(repo.0.join("service")).unwrap();
    repo.git(&["worktree", "add", "-qb", "separate", "service"]);
    let nested = Repo(repo.0.join("service"));
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.file("src/app.ts", "export const OuterChanged = 1;\n");
    repo.git(&["add", "src/app.ts"]);
    let index = repo.git_output(&["ls-files", "--stage", "-z"]).stdout;
    let hook = fs::read(repo.0.join(".githooks/pre-commit")).unwrap();

    failed(
        commit(&repo),
        "belongs to a nested Git repository or worktree",
    );
    failed(
        repo.repokit(&install),
        "belongs to a nested Git repository or worktree",
    );
    assert_eq!(nested.git(&["status", "--porcelain"]), "");
    assert_eq!(
        repo.git_output(&["ls-files", "--stage", "-z"]).stdout,
        index
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(repo.0.join(".githooks/pre-commit")).unwrap(), hook);
    assert!(!nested.0.join("docs/map.md").exists());
}

#[test]
fn install_rejects_nested_git_config_and_map_directories() {
    let repo = Repo::new("v054-hook-foreign-paths");
    repo.file("service/ci.toml", &with_map(CONFIG, "docs/map.md"));
    let nested = Repo(repo.0.join("service"));
    nested.git(&["init", "-q"]);
    nested.commit();
    failed(
        repo.repokit(&["--config", "service/ci.toml", "install-hooks", "--sync"]),
        "invalid --config path",
    );
    repo.file(".repokit.toml", &with_map(CONFIG, "service/docs/map.md"));
    for args in [vec!["install-hooks"], vec!["hook-pre-commit", "--sync"]] {
        failed(repo.repokit(&args), "invalid codemap.output");
    }
    assert_eq!(nested.git(&["status", "--porcelain"]), "");
    assert!(!repo.0.join(".githooks").exists());
    assert!(!repo
        .git_output(&["config", "--local", "--get", "core.hooksPath"])
        .status
        .success());
}

#[test]
fn sync_hook_normalizes_safe_map_path_components() {
    let repo = Repo::new("v054-hook-normalized-map");
    repo.file(".repokit.toml", &with_map(CONFIG, "./docs//./map.md"));
    repo.file("src/main.ts", "export const Before = 1;\n");
    repo.commit();
    succeeded(repo.repokit(&["install-hooks", "--sync"]));
    repo.file("src/main.ts", "export const After = 1;\n");
    repo.git(&["add", "src/main.ts"]);
    succeeded(commit(&repo));
    assert!(repo.git(&["show", "HEAD:docs/map.md"]).contains("After"));
}

#[test]
fn sync_hook_refuses_case_collisions_until_git_mv_preserves_the_mode() {
    let old = "docs/codemap.md";
    let new = "docs/CODEMAP.md";
    for (mode, permissions) in [("100644", 0o644), ("100755", 0o755)] {
        let repo = Repo::new(&format!("v054-hook-case-{mode}"));
        repo.git(&["config", "core.ignorecase", "true"]);
        repo.file(".repokit.toml", &with_map(CONFIG, old));
        repo.file("src/main.ts", "export const Before = 1;\n");
        succeeded(repo.repokit(&["sync"]));
        fs::set_permissions(repo.0.join(old), fs::Permissions::from_mode(permissions)).unwrap();
        succeeded(repo.repokit(&["install-hooks", "--sync"]));
        let head = repo.commit();
        let old_map = fs::read(repo.0.join(old)).unwrap();

        repo.file(".repokit.toml", &with_map(CONFIG, new));
        repo.file("src/main.ts", "export const After = 1;\n");
        repo.git(&["add", ".repokit.toml", "src/main.ts"]);
        let index = repo.git_output(&["ls-files", "--stage", "-z"]).stdout;
        failed(commit(&repo), "rename it with git mv");
        assert_eq!(
            repo.git_output(&["ls-files", "--stage", "-z"]).stdout,
            index
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(repo.0.join(old)).unwrap(), old_map);

        repo.git(&["mv", old, new]);
        succeeded(commit(&repo));
        let tree = repo.git(&["ls-tree", "-r", "HEAD", "--", "docs"]);
        assert_eq!(tree.lines().count(), 1);
        assert!(tree.starts_with(&format!("{mode} blob ")), "{tree}");
        assert!(tree.ends_with(&format!("\t{new}")), "{tree}");

        let parent = Repo::new(&format!("v054-hook-case-clone-{mode}"));
        let clone = parent.0.join("clone");
        repo.git(&["clone", "-q", "--no-local", ".", clone.to_str().unwrap()]);
        let clone = Repo(clone);
        assert_eq!(clone.git(&["status", "--porcelain"]), "");
        succeeded(clone.repokit(&["check"]));
    }
}

#[test]
fn sync_hook_does_not_write_a_map_in_a_submodule() {
    let source = Repo::new("v054-hook-submodule-source");
    source.file("src/main.ts", "export const Foreign = 1;\n");
    source.commit();

    let repo = Repo::new("v054-hook-submodule-owner");
    repo.file(".repokit.toml", CONFIG);
    repo.file("src/main.ts", "export const Before = 1;\n");
    succeeded(repo.repokit(&["install-hooks", "--sync"]));
    repo.commit();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        source.0.to_str().unwrap(),
        "service",
    ]);
    repo.commit();
    repo.file(".repokit.toml", &with_map(CONFIG, "service/docs/map.md"));
    repo.git(&["add", ".repokit.toml"]);
    let index = repo.git_output(&["ls-files", "--stage", "-z"]).stdout;

    failed(commit(&repo), "invalid codemap.output");
    assert_eq!(
        repo.git_output(&["ls-files", "--stage", "-z"]).stdout,
        index
    );
    assert!(!repo.0.join("service/docs/map.md").exists());
    let submodule = Repo(repo.0.join("service"));
    assert_eq!(submodule.git(&["status", "--porcelain"]), "");
    repo.git(&["submodule", "deinit", "--", "service"]);
    failed(commit(&repo), "belongs to a Git submodule");
    assert_eq!(
        repo.git_output(&["ls-files", "--stage", "-z"]).stdout,
        index
    );
    assert!(!submodule.0.join("docs/map.md").exists());
}

#[test]
fn plain_hook_works_with_a_wrapper_that_only_supports_check() {
    let repo = Repo::new("v054-hooks-pinned-wrapper");
    repo.file(".repokit.toml", CONFIG);
    repo.file("src/main.ts", "export const Before = 1;\n");
    repo.file(
        "scripts/repokit",
        r#"#!/bin/sh
if [ "$#" -eq 1 ] && [ "$1" = check ]; then
    exec repokit check
fi
if [ "$#" -eq 3 ] && [ "$1" = --config ] && [ "$3" = check ]; then
    exec repokit --config "$2" check
fi
echo "unrecognized subcommand '$1'" >&2
exit 2
"#,
    );
    fs::set_permissions(
        repo.0.join("scripts/repokit"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    succeeded(repo.repokit(&["sync"]));
    succeeded(repo.repokit(&["install-hooks"]));
    repo.git(&["add", "-A"]);
    succeeded(commit(&repo));

    let head = repo.git(&["rev-parse", "HEAD"]);
    let map = fs::read(repo.0.join("docs/CODEMAP.md")).unwrap();
    repo.file("src/main.ts", "export const After = 1;\n");
    repo.git(&["add", "src/main.ts"]);
    let index = repo.git_output(&["ls-files", "--stage", "-z"]).stdout;
    let result = commit(&repo);
    assert_eq!(result.status.code(), Some(1));
    failed(result, "out of date");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        repo.git_output(&["ls-files", "--stage", "-z"]).stdout,
        index
    );
    assert_eq!(fs::read(repo.0.join("docs/CODEMAP.md")).unwrap(), map);
}

#[test]
fn install_protects_global_hooks_paths_in_other_worktrees() {
    for case in ["onbranch", "gitdir", "worktree-override"] {
        let repo = Repo::new(&format!("v054-global-hook-{case}"));
        let parent = Repo::new(&format!("v054-global-hook-parent-{case}"));
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo.file(".repokit.toml", CONFIG);
        repo.file("src/main.ts", "export const Before = 1;\n");
        let head = repo.commit();
        let path = parent.0.join("linked");
        repo.git(&["worktree", "add", "-qb", "linked", path.to_str().unwrap()]);
        let linked = Repo(path);
        let include = match case {
            "onbranch" => "[includeIf \"onbranch:main\"]".to_owned(),
            "gitdir" => {
                let condition =
                    format!("gitdir:{}", repo.git(&["rev-parse", "--absolute-git-dir"]));
                format!("[includeIf {condition:?}]")
            }
            _ => {
                repo.git(&["config", "--local", "extensions.worktreeConfig", "true"]);
                linked.git(&["config", "--worktree", "core.hooksPath", ".githooks"]);
                "[include]".to_owned()
            }
        };
        parent.file("global", &format!("{include}\npath = global-hooks\n"));
        parent.file("global-hooks", "[core]\nhooksPath = .custom\n");
        let global = parent.0.join("global");
        custom_hook(&repo, ".custom/pre-commit");
        linked.file(".githooks/pre-commit", "# generated by repokit\n");
        repo.file("src/main.ts", "export const After = 1;\n");
        repo.git(&["add", "src/main.ts"]);

        let paths = [
            repo.0.join(".git/config"),
            worktree_config(&linked),
            global.clone(),
            parent.0.join("global-hooks"),
            repo.0.join(".custom/pre-commit"),
            repo.0.join(".githooks/pre-commit"),
            linked.0.join(".githooks/pre-commit"),
        ];
        let snapshot = || {
            paths
                .each_ref()
                .map(|path| fs::read(path).map_err(|err| err.kind()))
        };
        let before = snapshot();
        let commit_main = || {
            commit_command(&repo)
                .env("GIT_CONFIG_GLOBAL", &global)
                .output()
                .unwrap()
        };
        failed(commit_main(), "CUSTOM");
        failed(
            linked
                .command(env!("CARGO_BIN_EXE_repokit"))
                .env("GIT_CONFIG_GLOBAL", &global)
                .current_dir(linked.0.join("src"))
                .arg("install-hooks")
                .output()
                .unwrap(),
            "core.hooksPath already points elsewhere in worktree",
        );
        assert_eq!(snapshot(), before, "{case}");
        failed(commit_main(), "CUSTOM");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    }
}

#[test]
fn plain_hook_fails_when_root_config_missing_inside_parent_repo() {
    let parent = Repo::new("v054-sparse-parent");
    parent.file(
        ".repokit.toml",
        "[project]\nname = \"parent\"\n\n[codemap]\noutput = \"docs/PARENT.md\"\ninclude_dirs = [\"src\"]\n",
    );
    parent.file("src/parent.ts", "export const Parent = 1;\n");
    succeeded(parent.repokit(&["sync"]));
    parent.commit();
    let parent_map = fs::read(parent.0.join("docs/PARENT.md")).unwrap();

    let child_path = parent.0.join("child");
    fs::create_dir_all(&child_path).unwrap();
    let child = Repo(child_path);
    child.git(&["init", "-q"]);
    child.git(&["config", "user.name", "Test"]);
    child.git(&["config", "user.email", "test@example.com"]);
    child.file(
        ".repokit.toml",
        "[project]\nname = \"child\"\n\n[codemap]\noutput = \"docs/CHILD.md\"\ninclude_dirs = [\"src\"]\n\n[[arch_lint.rules]]\nname = \"forbidden\"\nfrom = [\"src/**\"]\nforbid_pattern = \"PROHIBITED\"\n",
    );
    child.file("src/app.ts", "export const Child = 1;\n");
    succeeded(child.repokit(&["sync"]));
    succeeded(child.repokit(&["install-hooks"]));
    let head = child.commit();
    let child_map = fs::read(child.0.join("docs/CHILD.md")).unwrap();

    child.git(&[
        "sparse-checkout",
        "set",
        "--no-cone",
        "/src/",
        "/docs/",
        "/.githooks/",
    ]);
    assert!(!child.0.join(".repokit.toml").exists());
    child.file(
        "src/app.ts",
        "export const ChildChanged = 2;\n// PROHIBITED\n",
    );
    child.git(&["add", "src/app.ts"]);
    let index = child.git_output(&["ls-files", "--stage", "-z"]).stdout;

    failed(commit(&child), ".repokit.toml not found");
    assert_eq!(child.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        child.git_output(&["ls-files", "--stage", "-z"]).stdout,
        index
    );
    assert_eq!(
        fs::read(parent.0.join("docs/PARENT.md")).unwrap(),
        parent_map
    );
    assert_eq!(fs::read(child.0.join("docs/CHILD.md")).unwrap(), child_map);
}
