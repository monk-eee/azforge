use std::io;
use win32job::{ExtendedLimitInfo, Job};

pub(super) fn run(server: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    // Git inherits this private job at creation, before process-wrap can
    // assign its per-command job for cancellation. Never modify a launcher's job.
    let job = Job::create_with_limit_info(ExtendedLimitInfo::new().limit_kill_on_job_close())?;
    job.assign_current_process().map_err(|error| {
        let error = io::Error::from(error);
        io::Error::new(
            error.kind(),
            format!(
                "Windows refused to put Azforge in its own job: {error}. \
                 The program that started Azforge may restrict nested jobs."
            ),
        )
    })?;
    // Closing the last handle would kill us too. Let Windows close the
    // non-inheritable handle at process exit, including on a hard kill.
    std::mem::forget(job);

    server()
}

#[cfg(test)]
mod tests {
    use super::*;
    use process_wrap::tokio::{CommandWrap, JobObject, KillOnDrop};
    use std::{io::Read, process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        process::Command,
        time::timeout,
    };

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "test-owned child handles and pipes")]
    async fn hard_kill_during_git_spawn() -> io::Result<()> {
        const HELPER: &str = "AZFORGE_TEST_PAUSE_SPAWN";
        if std::env::var_os(HELPER).is_some() {
            // Wait until our launcher has placed us in its own job.
            io::stdin().read_exact(&mut [0])?;
            return run(|| {
                let mut git = crate::git::git_command(&std::env::current_dir()?);
                git.arg("--version")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                let mut command = CommandWrap::from(git);
                command.wrap(KillOnDrop).wrap(JobObject);
                command.spawn_with(|cmd| {
                    let _git = cmd.spawn()?;
                    // process-wrap has created Git suspended but hasn't assigned its job yet.
                    println!("git suspended");
                    loop {
                        std::thread::park();
                    }
                })?;
                Ok(())
            });
        }

        // The launcher's job also cleans up a stranded Git if the regression returns.
        let outer =
            Job::create_with_limit_info(ExtendedLimitInfo::new().limit_kill_on_job_close())?;
        let mut launch = Command::new(std::env::current_exe()?);
        launch
            .args([
                "--exact",
                "windows_job::tests::hard_kill_during_git_spawn",
                "--nocapture",
            ])
            .env(HELPER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut sibling = launch.spawn()?;
        let mut server = launch.spawn()?;
        for child in [&sibling, &server] {
            outer.assign_process(child.raw_handle().unwrap() as isize)?;
        }
        server.stdin.take().unwrap().write_all(&[1]).await?;
        let mut stdout = BufReader::new(server.stdout.take().unwrap()).lines();
        timeout(Duration::from_secs(15), async {
            while let Some(line) = stdout.next_line().await? {
                if line.ends_with("git suspended") {
                    return Ok(());
                }
            }
            Err(io::Error::other("server exited before spawning Git"))
        })
        .await??;
        assert_eq!(outer.query_process_id_list()?.len(), 3);
        server.kill().await?;
        timeout(Duration::from_secs(8), async {
            while stdout.next_line().await?.is_some() {}
            server
                .stderr
                .take()
                .unwrap()
                .read_to_end(&mut Vec::new())
                .await?;
            while outer.query_process_id_list()?.len() > 1 {
                tokio::task::yield_now().await;
            }
            io::Result::Ok(())
        })
        .await??;
        assert_eq!(
            outer.query_process_id_list()?,
            [sibling.id().unwrap() as usize]
        );
        sibling.kill().await
    }
}
