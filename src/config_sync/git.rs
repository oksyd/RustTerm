//! A private bare object store. Remote files are read as data; there is no checkout,
//! index, working-tree filter, or remote-provided executable.
use crate::i18n::{messages as key, tr};
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const BRANCH: &str = "refs/heads/rustterm-sync";
const MAX_SNAPSHOT: usize = 32 * 1024 * 1024;
pub(super) struct Repository {
    directory: PathBuf,
    remote: String,
}
pub(super) struct Files {
    pub wrapped: Vec<u8>,
    pub snapshot: Vec<u8>,
}

/// Check a repository address without contacting Git or accessing the repository.
pub fn validate_remote(remote: &str) -> Result<()> {
    ensure!(
        !remote.is_empty()
            && remote.len() <= 4096
            && remote.trim() == remote
            && !remote.starts_with('-')
            && !remote.contains("::")
            && !remote.chars().any(char::is_control),
        tr(key::SYNC_ERROR_INVALID_REPOSITORY)
    );
    if Path::new(remote).is_absolute() {
        return Ok(());
    }
    if remote.contains("://") {
        let url = url::Url::parse(remote)?;
        ensure!(
            matches!(url.scheme(), "https" | "ssh")
                && url.host().is_some()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "ssh" || url.username().is_empty()),
            tr(key::SYNC_ERROR_REPOSITORY_FORMAT)
        );
    } else {
        let (host, path) = remote
            .split_once(':')
            .context(tr(key::SYNC_ERROR_REPOSITORY_PATH))?;
        ensure!(
            !host.is_empty()
                && !path.is_empty()
                && !host.contains(['/', '\\', ' '])
                && !host.rsplit('@').next().unwrap_or("").starts_with('-'),
            tr(key::SYNC_ERROR_INVALID_SSH)
        );
    }
    Ok(())
}

fn object_id(bytes: &[u8]) -> Result<String> {
    let id = std::str::from_utf8(bytes)?.trim();
    ensure!(
        matches!(id.len(), 40 | 64) && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid Git object identifier"
    );
    Ok(id.to_owned())
}

impl Repository {
    pub fn open(directory: &Path, remote: &str) -> Result<Self> {
        validate_remote(remote)?;
        crate::config::ensure_directory(directory)?;
        let repo = Self {
            directory: directory.into(),
            remote: remote.into(),
        };
        repo.run(
            &["init", "--quiet", "--bare", "--template="],
            None,
            "initialize the local Git cache",
        )?;
        Ok(repo)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
        ] {
            command.env_remove(var);
        }
        command
            .current_dir(&self.directory)
            .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "Never")
            .env("GIT_AUTHOR_NAME", "RustTerm")
            .env("GIT_COMMITTER_NAME", "RustTerm")
            .env("GIT_AUTHOR_EMAIL", "rustterm@localhost")
            .env("GIT_COMMITTER_EMAIL", "rustterm@localhost")
            .args([
                "-c",
                "core.hooksPath=disabled-hooks",
                "-c",
                "gc.auto=0",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "http.lowSpeedLimit=1",
                "-c",
                "http.lowSpeedTime=30",
            ])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
            command.env(
                "GIT_SSH_COMMAND",
                "ssh -o BatchMode=yes -o ConnectTimeout=15",
            );
        }
        command
    }

    // Network commands can outlive the UI action when a credential helper or
    // SSH connection stalls. They only need an exit status, never a data pipe.
    fn remote(&self, args: &[&str]) -> Result<std::process::ExitStatus> {
        use std::time::{Duration, Instant};
        let mut command = self.command(args);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .context(tr(key::SYNC_ERROR_GIT_UNAVAILABLE))?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                #[cfg(unix)]
                {
                    use rustix::process::{Pid, Signal, kill_process_group};
                    let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!(tr(key::SYNC_ERROR_TIMEOUT));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn run(&self, args: &[&str], input: Option<&[u8]>, action: &str) -> Result<Vec<u8>> {
        let mut command = self.command(args);
        command.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = command
            .spawn()
            .context(tr(key::SYNC_ERROR_GIT_UNAVAILABLE))?;
        // Input is only supplied to object-writing plumbing with a fixed-size hash as output.
        let written = match (input, child.stdin.take()) {
            (Some(data), Some(mut stdin)) => stdin.write_all(data),
            _ => Ok(()),
        };
        let output = child.wait_with_output()?;
        written?;
        ensure!(output.status.success(), "Git could not {action}");
        Ok(output.stdout)
    }

    pub fn fetch(&self) -> Result<Option<String>> {
        let status = self.remote(&[
            "ls-remote",
            "--exit-code",
            "--refs",
            "--",
            &self.remote,
            BRANCH,
        ])?;
        if status.code() == Some(2) {
            return Ok(None);
        }
        ensure!(status.success(), tr(key::SYNC_ERROR_REMOTE_UNAVAILABLE));
        ensure!(
            self.remote(&[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                &self.remote,
                BRANCH
            ])?
            .success(),
            tr(key::SYNC_ERROR_FETCH_FAILED)
        );
        Ok(Some(object_id(&self.run(
            &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
            None,
            "read the fetched commit",
        )?)?))
    }

    fn blob(&self, commit: &str, name: &str, limit: usize) -> Result<Vec<u8>> {
        let spec = format!("{commit}:{name}");
        let size = self.run(
            &["cat-file", "-s", &spec],
            None,
            "read the encrypted configuration format",
        )?;
        ensure!(
            std::str::from_utf8(&size)?.trim().parse::<usize>()? <= limit,
            "Encrypted object exceeds the size limit"
        );
        self.run(
            &["cat-file", "blob", &spec],
            None,
            "read the encrypted configuration",
        )
    }

    pub fn read(&self, commit: &str) -> Result<Files> {
        object_id(commit.as_bytes())?;
        let tree_size = self.run(
            &["cat-file", "-s", &format!("{commit}^{{tree}}")],
            None,
            "read the configuration tree",
        )?;
        ensure!(
            std::str::from_utf8(&tree_size)?.trim().parse::<usize>()? <= 512,
            "Unrecognized configuration branch"
        );
        let names = self.run(
            &["ls-tree", "--name-only", commit],
            None,
            "read the configuration tree",
        )?;
        ensure!(
            names == b"key.age\nsnapshot.enc\n",
            "Unrecognized configuration branch"
        );
        Ok(Files {
            wrapped: self.blob(commit, "key.age", 4096)?,
            snapshot: self.blob(commit, "snapshot.enc", MAX_SNAPSHOT)?,
        })
    }

    pub fn check_history(&self, base: &str, head: &str) -> Result<()> {
        object_id(base.as_bytes())?;
        object_id(head.as_bytes())?;
        self.run(
            &["merge-base", "--is-ancestor", base, head],
            None,
            "verify the synchronized history; the remote branch may have been replaced",
        )?;
        Ok(())
    }

    pub fn publish(&self, parent: Option<&str>, files: &Files) -> Result<String> {
        ensure!(
            files.snapshot.len() <= MAX_SNAPSHOT && files.wrapped.len() <= 4096,
            "Encrypted configuration exceeds the size limit"
        );
        let write_blob = |bytes: &[u8]| {
            object_id(&self.run(
                &["hash-object", "-w", "--stdin"],
                Some(bytes),
                "write an encrypted object",
            )?)
        };
        let key = write_blob(&files.wrapped)?;
        let snap = write_blob(&files.snapshot)?;
        let entries = format!("100644 blob {key}\tkey.age\n100644 blob {snap}\tsnapshot.enc\n");
        let tree = object_id(&self.run(
            &["mktree"],
            Some(entries.as_bytes()),
            "create an encrypted tree",
        )?)?;
        let mut args = vec![
            "commit-tree",
            &tree,
            "-m",
            "Synchronize RustTerm configuration",
        ];
        if let Some(id) = parent {
            object_id(id.as_bytes())?;
            args.extend(["-p", id]);
        }
        let commit = object_id(&self.run(&args, None, "create the configuration commit")?)?;
        let lease = format!("--force-with-lease={BRANCH}:{}", parent.unwrap_or(""));
        let refspec = format!("{commit}:{BRANCH}");
        ensure!(
            self.remote(&[
                "push",
                "--quiet",
                "--no-verify",
                &lease,
                "--",
                &self.remote,
                &refspec
            ])?
            .success(),
            tr(key::SYNC_ERROR_PUSH_FAILED)
        );
        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    fn two_devices_use_a_dedicated_branch_and_a_stale_writer_cannot_publish() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("personal.git");
        assert!(
            Command::new("git")
                .args(["init", "--bare", "-q", "--initial-branch=main"])
                .arg(&remote)
                .status()
                .unwrap()
                .success()
        );
        let a = Repository::open(&dir.path().join("first"), remote.to_str().unwrap()).unwrap();
        let b = Repository::open(&dir.path().join("second"), remote.to_str().unwrap()).unwrap();
        let tree = object_id(&a.run(&["mktree"], Some(b""), "create test tree").unwrap()).unwrap();
        let main = object_id(
            &a.run(
                &["commit-tree", &tree, "-m", "Personal configuration"],
                None,
                "create test commit",
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            a.remote(&["push", "--", &a.remote, &format!("{main}:refs/heads/main")])
                .unwrap()
                .success()
        );
        assert!(a.fetch().unwrap().is_none());
        let content = Files {
            wrapped: b"wrapped key".to_vec(),
            snapshot: b"ciphertext".to_vec(),
        };
        let first = a.publish(None, &content).unwrap();
        assert_eq!(b.fetch().unwrap().as_deref(), Some(first.as_str()));
        assert_eq!(b.read(&first).unwrap().snapshot, content.snapshot);
        let second = b
            .publish(
                Some(&first),
                &Files {
                    wrapped: content.wrapped.clone(),
                    snapshot: b"second".to_vec(),
                },
            )
            .unwrap();
        assert!(a.publish(Some(&first), &content).is_err());
        assert_eq!(a.fetch().unwrap().as_ref(), Some(&second));
        let refs = Command::new("git")
            .arg("--git-dir")
            .arg(remote)
            .args(["for-each-ref", "--format=%(objectname) %(refname)"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(refs.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                format!("{main} refs/heads/main"),
                format!("{second} {BRANCH}")
            ]
        );
    }
}
