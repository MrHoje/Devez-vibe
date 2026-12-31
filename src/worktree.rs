use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::language::tr;

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.current_dir(cwd).args(args);
    crate::child_process::isolate_launcher(&mut command);
    let output = command.output().context(tr("Git을 실행할 수 없습니다.", "Can't run Git."))?;
    if !output.status.success() {
        bail!("{}", crate::output_text::command_output(&output.stderr).trim());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worktree_creation_preserves_source_and_checks_names() {
        let temp = std::env::temp_dir().join(format!(
            "dvz-worktree-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = temp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]).unwrap();
        std::fs::write(repo.join("tracked.txt"), "committed").unwrap();
        git(&repo, &["add", "tracked.txt"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )
        .unwrap();
        std::fs::write(repo.join("uncommitted.txt"), "keep").unwrap();
        let first = prepare(&repo, None).unwrap();
        assert_eq!(first.file_name().unwrap(), "main-worktree-1");
        assert!(first.join(".git").is_file());
        assert!(!first.join("tracked.txt").exists());
        checkout(&first).unwrap();
        assert_eq!(std::fs::read_to_string(first.join("tracked.txt")).unwrap(), "committed");
        assert!(git(&first, &["status", "--porcelain"]).unwrap().is_empty());
        assert!(!first.join("uncommitted.txt").exists());
        assert_eq!(
            git(&first, &["branch", "--show-current"]).unwrap(),
            "main-worktree-1"
        );
        git(&repo, &["branch", "main-worktree-2"]).unwrap();
        let third = create(&repo, None).unwrap();
        assert_eq!(third.file_name().unwrap(), "main-worktree-3");
        assert_eq!(
            git(&third, &["rev-parse", "HEAD"]).unwrap(),
            git(&repo, &["rev-parse", "HEAD"]).unwrap()
        );
        std::fs::create_dir_all(temp.join("repo.worktrees/main-worktree-4")).unwrap();
        let fifth = create(&repo, None).unwrap();
        assert_eq!(fifth.file_name().unwrap(), "main-worktree-5");
        let named = create(&repo, Some("login")).unwrap();
        assert_eq!(named, temp.join("repo.worktrees/main-worktree-login"));
        assert_eq!(
            git(&named, &["branch", "--show-current"]).unwrap(),
            "main-worktree-login"
        );
        assert!(create(&repo, Some("login")).is_err());
        let nested = create(&first, Some("feature/login")).unwrap();
        assert_eq!(
            nested,
            temp.join("repo.worktrees/main-worktree-1-worktree-feature/login")
        );
        let conflict = prepare(&repo, Some("conflict")).unwrap();
        std::fs::write(conflict.join("tracked.txt"), "external edit").unwrap();
        assert!(checkout(&conflict).is_err());
        assert_eq!(std::fs::read_to_string(conflict.join("tracked.txt")).unwrap(), "external edit");
        std::fs::remove_file(conflict.join("tracked.txt")).unwrap();
        checkout(&conflict).unwrap();
        for name in [
            "../escape",
            "/absolute",
            "C:/escape",
            "--force",
            "foo\\bar",
            "foo/../escape",
            "bad name",
        ] {
            assert!(create(&repo, Some(name)).is_err(), "{name}");
        }
        git(&repo, &["checkout", "--detach"]).unwrap();
        assert!(create(&repo, None).is_err());
        assert!(create(&repo, Some("detached-work")).is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("uncommitted.txt")).unwrap(),
            "keep"
        );
        assert!(create(&temp, None).is_err());
        for path in [&first, &third, &fifth, &named, &nested, &conflict] {
            git(&repo, &["worktree", "remove", path.to_str().unwrap()]).unwrap();
        }
        std::fs::remove_dir_all(temp).unwrap();
    }

    /// 제공자마다 옮겨 간 폴더를 다르게 알린다. 여기 명령은 실제로 받은 모양이다.
    #[test]
    fn finished_items_name_the_checkout_they_worked_in() {
        let temp = std::env::temp_dir().join(format!(
            "dvz-worked-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let (repo, other) = (temp.join("repo"), temp.join("other"));
        for folder in [&repo, &other] {
            std::fs::create_dir_all(folder).unwrap();
            git(folder, &["init", "-q", "-b", "main"]).unwrap();
            git(folder, &["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                "commit", "-q", "--allow-empty", "-m", "initial"]).unwrap();
        }
        for (branch, path) in [("t1", ".claude/worktrees/t1"), ("t10", ".claude/worktrees/t10"), ("side", "../side")] {
            git(&repo, &["worktree", "add", "-q", "-b", branch, path]).unwrap();
        }
        git(&repo, &["worktree", "add", "-q", "--detach", "../base"]).unwrap();
        git(&other, &["worktree", "add", "-q", "-b", "foreign", "../foreign"]).unwrap();

        let (t1, t10) = (repo.join(".claude/worktrees/t1"), repo.join(".claude/worktrees/t10"));
        let run = |cwd: Option<&Path>, command: &str| json!({ "type": "commandExecution", "cwd": cwd, "command": command, "status": "completed" });
        let edit = |path: PathBuf| json!({ "type": "fileChange", "status": "completed", "changes": [{ "path": path }] });
        let with = |mut item: Value, key: &str, value: Value| { item[key] = value; item };
        // Git Bash 표기: `C:\a`는 `/c/a`가 된다.
        let bash = |path: &Path| match path.to_string_lossy().replace('\\', "/").split_once(':') {
            Some((drive, rest)) => format!("/{}{rest}", drive.to_lowercase()),
            None => path.to_string_lossy().into_owned(),
        };
        let main = Some(repo.as_path());
        for (item, expected) in [
            (run(Some(&t1), "git status"), Some(&t1)),
            (run(Some(Path::new("")), "Set-Location .claude/worktrees/t1; git status"), Some(&t1)),
            (run(None, "cd .claude/worktrees/t1 && git commit -m x"), Some(&t1)),
            (run(main, r#""C:\\powershell.exe" -Command '$wt = Join-Path $root '"'.claude/worktrees/t1'; Set-Location -LiteralPath $wt""#), Some(&t1)),
            (with(run(main, &format!("cd {} && pytest", bash(&t10))), "status", json!("failed")), Some(&t10)),
            (run(main, "git worktree add -b t1 .claude\\worktrees\\t1 HEAD"), Some(&t1)),
            (run(main, "W=.claude/worktrees/t10; cat a.txt; cd \"${W}/src\" && ls"), Some(&t10)),
            (run(main, "cd ../side && cargo test"), Some(&temp.join("side"))),
            (json!({ "type": "dynamicToolCall", "tool": "PowerShell", "arguments": { "command": "ls" }, "cwd": t1 }), Some(&t1)),
            (edit(t1.join("src/a.rs")), Some(&t1)),
            // 원래 폴더에서 고치거나 커밋하면 돌아온 것이다.
            (edit(repo.join("src/a.rs")), Some(&repo)),
            (run(main, "git merge t1"), Some(&repo)),
            (run(None, &format!("cd {} && git commit -m x", bash(&repo))), Some(&repo)),
            (with(run(main, "cd .claude/worktrees/t1 && ls; cd ../../.."), "cwdMoved", json!(true)), Some(&repo)),
            // 옮겼다는 근거가 아닌 것들.
            (run(main, "cargo build"), None),
            (run(main, "git -C .claude/worktrees/t1 log && cat .claude/worktrees/t1/a.rs"), None),
            (run(main, "cd ../elsewhere && python - <<EOF\nopen('.claude/worktrees/t1/a.rs')\nEOF"), None),
            (run(main, "S=../elsewhere; W=.claude/worktrees/t1; cd $S && diff a.rs $W/a.rs"), None),
            (run(main, "git merge-base main t1"), None),
            (run(None, "git commit -m x"), None),
            (run(main, "cd ../elsewhere && git commit -m x"), None),
            (with(run(main, "git merge t1"), "status", json!("failed")), None),
            (with(run(Some(&t1), "ls"), "status", json!("declined")), None),
            (with(edit(t1.join("a.rs")), "status", json!("failed")), None),
            (edit(temp.join("note.md")), None),
            (run(main, "git worktree add --detach ../base HEAD"), None),
            (run(Some(&temp.join("base")), "cargo bench"), None),
            (run(Some(&temp.join("foreign")), "git log"), None),
            (json!({ "type": "dynamicToolCall", "tool": "PowerShell", "arguments": { "command": "cd .claude/worktrees/t1" } }), None),
        ] {
            let found = worked_root(&repo, &item);
            let same = match (&found, expected) {
                (Some(found), Some(expected)) => same_folder(found, expected),
                (found, expected) => found.is_none() && expected.is_none(),
            };
            assert!(same, "{item}: {found:?}");
        }
        // 작업 트리에서 시작한 대화는 원래 체크아웃을 봤다고 표시를 바꾸지 않는다.
        assert_eq!(worked_root(&t1, &run(main, "git log")), None);
        // 저장소가 아닌 상위 폴더에서 시작해도 작업 트리는 따라간다.
        assert!(worked_root(&temp, &run(Some(&t1), "ls")).is_some_and(|root| same_folder(&root, &t1)));
        assert_eq!(worked_root(&temp, &edit(other.join("a.rs"))), Some(temp.clone()));
        assert_eq!(worked_root(&temp, &edit(temp.join("note.md"))), None);
        std::fs::remove_dir_all(temp).unwrap();
    }
}

#[cfg(test)]
fn create(cwd: &Path, requested: Option<&str>) -> Result<PathBuf> {
    let path = prepare(cwd, requested)?;
    checkout(&path)?;
    Ok(path)
}

pub fn checkout(path: &Path) -> Result<()> {
    git(path, &["read-tree", "HEAD"])?;
    // Do not overwrite a file created externally while the new screen is open.
    git(path, &["checkout-index", "--all"])?;
    Ok(())
}

pub fn prepare(cwd: &Path, requested: Option<&str>) -> Result<PathBuf> {
    let common = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let root = Path::new(&common)
        .parent()
        .context(tr("저장소 경로가 없습니다.", "There is no repository path."))?;
    let directory = root.with_file_name(format!(
        "{}.worktrees",
        root.file_name()
            .context(tr("저장소 이름이 없습니다.", "There is no repository name."))?
            .to_string_lossy()
    ));
    let branches = git(
        cwd,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )?;
    let branch = git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .context(tr(
            "현재 브랜치가 없습니다. 브랜치를 체크아웃한 뒤 /worktree를 실행하세요.",
            "There is no current branch. Check out a branch, then run /worktree.",
        ))?;
    let name = match requested {
        Some(name) => {
            git(cwd, &["check-ref-format", "--branch", name])?;
            format!("{branch}-worktree-{name}")
        }
        None => (1_u64..)
            .map(|index| format!("{branch}-worktree-{index}"))
            .find(|name| {
                !branches.lines().any(|branch| branch == name)
                    && directory.join(name).symlink_metadata().is_err()
            })
            .context(tr("사용 가능한 작업 트리 이름이 없습니다.", "No worktree name is available."))?,
    };
    // Names become both branch names and relative paths; reject traversal and Windows path syntax.
    if name.is_empty()
        || name.starts_with('-')
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || name
            .chars()
            .any(|ch| ch.is_control() || "\\:<>\"|?*".contains(ch))
        || Path::new(&name)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!(tr(
            "작업 트리 이름에는 상대 브랜치 이름을 사용하세요.",
            "Use a relative branch name for the worktree name.",
        ));
    }
    git(cwd, &["check-ref-format", "--branch", &name])?;
    let path = directory.join(&name);
    if path.symlink_metadata().is_ok() || branches.lines().any(|branch| branch == name) {
        bail!(tr(
            format!("이미 존재하는 작업 트리 또는 브랜치 이름입니다: {name}"),
            format!("A worktree or branch with that name already exists: {name}"),
        ));
    }
    // Never follow an existing symlink/junction in the destination's ancestors.
    for ancestor in path.ancestors().skip(1) {
        if let Ok(metadata) = ancestor.symlink_metadata() {
            let linked = ancestor.display();
            if metadata.file_type().is_symlink() {
                bail!(tr(
                    format!("작업 트리 경로에 연결된 폴더가 있습니다: {linked}"),
                    format!("The worktree path goes through a linked folder: {linked}"),
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    bail!(tr(
                        format!("작업 트리 경로에 연결된 폴더가 있습니다: {linked}"),
                        format!("The worktree path goes through a linked folder: {linked}"),
                    ));
                }
            }
        }
    }
    git(
        cwd,
        &[
            "worktree",
            "add",
            "--no-checkout",
            "-b",
            &name,
            path.to_str()
                .context(tr("작업 트리 경로를 읽을 수 없습니다.", "Can't read the worktree path."))?,
            "HEAD",
        ],
    )?;
    Ok(path)
}

/// 폴더가 속한 Git 체크아웃.
pub struct Checkout {
    pub root: PathBuf,
    pub branch: String,
    /// `git worktree`로 만든 작업 트리다.
    pub linked: bool,
    /// 브랜치 없이 커밋만 꺼낸 상태다.
    detached: bool,
    git_dir: PathBuf,
}

impl Checkout {
    /// 한 저장소의 작업 트리들이 함께 쓰는 `.git`.
    fn common_dir(&self) -> PathBuf {
        let shared = fs::read_to_string(self.git_dir.join("commondir")).unwrap_or_default();
        self.git_dir.join(shared.trim())
    }

    fn linked_roots(&self) -> impl Iterator<Item = PathBuf> {
        fs::read_dir(self.common_dir().join("worktrees")).into_iter().flatten().flatten().filter_map(|entry| {
            let marker = entry.path().join(fs::read_to_string(entry.path().join("gitdir")).ok()?.trim());
            Some(crate::plain_windows_path(marker.parent()?.canonicalize().ok()?))
        })
    }
}

pub fn locate(path: &Path) -> Option<Checkout> {
    path.ancestors().find_map(|root| {
        let marker = root.join(".git");
        let (git_dir, linked) = if marker.is_dir() {
            (marker, false)
        } else {
            let file = fs::read_to_string(&marker).ok()?;
            let git_dir = root.join(file.trim().strip_prefix("gitdir:")?.trim());
            let linked = git_dir.join("commondir").is_file();
            (git_dir, linked)
        };
        let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        let branch = head.strip_prefix("ref: refs/heads/");
        Some(Checkout {
            root: root.to_owned(),
            branch: branch.map(ToOwned::to_owned)
                .or_else(|| (head.chars().count() >= 7).then(|| head.chars().take(7).collect()))?,
            linked,
            detached: branch.is_none(),
            git_dir,
        })
    })
}

/// 끝난 명령이나 파일 수정이 이뤄진 체크아웃의 루트. 옮겼다고 볼 근거가 없으면 `None`이다.
///
/// 명령 폴더를 `cwd`로 주는 제공자도 있고 명령 안에서만 옮기는 제공자도 있어 둘 다 본다.
/// 원래 폴더에서 조회나 빌드만 한 것은 돌아왔다는 근거가 아니다. 작업 트리에서 일하는
/// 중에도 폴더를 따로 정하지 않은 명령은 원래 폴더에서 돌기 때문이다.
pub fn worked_root(session: &Path, item: &Value) -> Option<PathBuf> {
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    let edited = text("type") == Some("fileChange");
    let failed = text("status") == Some("failed");
    if text("status") == Some("declined") || (edited && failed) {
        return None;
    }
    let folder = match text("type")? {
        "fileChange" => Some(item.get("changes")?.as_array()?.last()?.get("path")?.as_str()?),
        "commandExecution" => text("cwd"),
        // Claude의 PowerShell은 일반 도구로 오므로 실행 폴더가 있을 때만 셸로 본다.
        _ => Some(text("cwd")?),
    };
    let target = session.join(folder.unwrap_or_default());
    let (destinations, commits) = if edited {
        Default::default()
    } else {
        let line = flat(text("command").or_else(|| item.pointer("/arguments/command")?.as_str())?);
        (moving_parts(&line, failed), !failed && rewrites_checkout(&line))
    };
    // Claude는 셸이 스스로 옮긴 결과를 알려 주므로 명령 글보다 먼저 본다.
    let moved = edited || item.get("cwdMoved") == Some(&Value::Bool(true));
    // 대부분은 원래 폴더에서 조회만 한 명령이라 파일을 읽기 전에 거른다.
    if !moved && !commits && destinations.is_empty() && target == session {
        return None;
    }

    let home = locate(session);
    let at_home = |place: &Checkout| home.as_ref().is_some_and(|home| same_folder(&home.root, &place.root));
    // 다른 저장소의 작업 트리와, 비교하려고 잠깐 꺼낸 브랜치 없는 작업 트리는 따라가지 않는다.
    let visited = |path: &Path| {
        locate(path)
            .filter(|place| place.linked && !place.detached && !at_home(place))
            .filter(|place| home.as_ref().is_none_or(|home| same_folder(&home.common_dir(), &place.common_dir())))
            .map(|place| place.root)
    };
    if let Some(root) = visited(&target) {
        return Some(root);
    }
    let Some(home) = home.as_ref() else {
        // 저장소가 아닌 폴더에서 시작한 대화는 다른 체크아웃으로 넘어가면 보일 브랜치가 없다.
        return (moved && locate(&target).is_some()).then(|| session.to_owned());
    };
    // 이어 연 Claude 기록에는 실행 폴더가 없다. 그런 명령은 스스로 옮긴 경로만 본다.
    let stayed_home = folder.is_some() && locate(&target).is_some_and(|place| at_home(&place));
    if moved {
        return stayed_home.then(|| home.root.clone());
    }
    if let Some((_, root)) = home
        .linked_roots()
        .filter_map(|root| Some((last_mention(&destinations, &root, session)?, root)))
        .max()
        && let Some(root) = visited(&root)
    {
        return Some(root);
    }
    let returned = if destinations.is_empty() {
        stayed_home
    } else {
        last_mention(&destinations, &home.root, session).is_some()
    };
    (commits && returned).then(|| home.root.clone())
}

/// 지금 폴더의 브랜치나 커밋을 바꾸는 Git 명령이 있다.
fn rewrites_checkout(line: &str) -> bool {
    words(line).windows(2).any(|pair| {
        pair[0] == "git"
            && matches!(
                pair[1],
                "commit" | "merge" | "pull" | "checkout" | "switch" | "rebase" | "cherry-pick" | "revert" | "reset"
            )
    })
}

fn words(text: &str) -> Vec<&str> {
    text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-').filter(|word| !word.is_empty()).collect()
}

/// 명령에서 폴더를 옮기거나 작업 트리를 만드는 문장만 모은다. 다른 문장에 나온 경로는 읽기만
/// 했을 수 있다. 변수로 옮겼으면 그 값을 넣은 문장도 함께 본다.
fn moving_parts(line: &str, failed: bool) -> String {
    let parts = line.split([';', '&', '|', '\n']).collect::<Vec<_>>();
    let mut found = parts
        .iter()
        .filter(|part| {
            let words = words(part);
            words.iter().any(|word| matches!(*word, "cd" | "chdir" | "pushd" | "sl" | "set-location" | "push-location"))
                || (!failed && words.windows(2).any(|pair| pair == ["worktree", "add"]))
        })
        .copied()
        .collect::<Vec<_>>();
    let names = found
        .iter()
        .flat_map(|part| part.split('$').skip(1))
        .filter_map(|rest| rest.split(|ch: char| !ch.is_alphanumeric() && ch != '_').find(|name| !name.is_empty()))
        .flat_map(|name| [format!("{name}="), format!("{name} =")])
        .collect::<Vec<_>>();
    found.extend(parts.iter().filter(|part| names.iter().any(|name| part.contains(name.as_str()))));
    found.join("\n")
}

/// `C:\a`, `C:\\a`, `/c/a`를 견줄 수 있게 구분자와 대소문자를 맞춘다.
fn flat(text: &str) -> String {
    text.to_lowercase().replace('\\', "/").replace("//", "/")
}

/// 명령에서 `root`를 마지막으로 가리킨 위치.
fn last_mention(line: &str, root: &Path, session: &Path) -> Option<usize> {
    let (root, session) = (flat(&root.to_string_lossy()), flat(&session.to_string_lossy()));
    // 드라이브는 셸마다 `D:/`, `/d/`로 달라 그 뒤만 비교한다.
    let absolute = root.split_once(':').map_or(root.as_str(), |(_, path)| path);
    let relative = root.strip_prefix(&format!("{session}/")).map(ToOwned::to_owned).or_else(|| {
        let (parent, _) = session.rsplit_once('/')?;
        Some(format!("../{}", root.strip_prefix(&format!("{parent}/"))?))
    });
    let in_name = |ch: char| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.');
    [Some(absolute.to_owned()), relative]
        .into_iter()
        .flatten()
        .filter_map(|path| {
            line.rmatch_indices(&path).map(|(at, _)| at).find(|at| {
                !line[at + path.len()..].starts_with(in_name)
                    && (path.starts_with('/') || !line[..*at].ends_with(in_name))
            })
        })
        .max()
}

fn same_folder(left: &Path, right: &Path) -> bool {
    matches!((left.canonicalize(), right.canonicalize()), (Ok(left), Ok(right)) if left == right)
}
