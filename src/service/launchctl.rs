use super::environment;
use anyhow::{bail, Context, Result};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) fn checked_launchctl(args: &[&str]) -> Result<()> {
    let (success, _) = launchctl(args)?;
    if !success {
        bail!("launchctl refused the service operation; inspect service status before retrying")
    }
    Ok(())
}
fn launchctl(args: &[&str]) -> Result<(bool, String)> {
    launchctl_before(args, None)
}

pub(super) fn launchctl_before(args: &[&str], until: Option<Instant>) -> Result<(bool, String)> {
    let mut child = Command::new("/bin/launchctl")
        .args(args)
        .env_clear()
        .envs(environment()?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().context("launchctl stdout missing")?;
    let mut stderr = child.stderr.take().context("launchctl stderr missing")?;
    for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Cannot bound launchctl output")
        }
    }
    // launchd can defer a rapid restart for its 10-second throttle interval.
    // Killing kickstart early leaves the job scheduled despite a reported failure.
    let limit = if args.first() == Some(&"kickstart") {
        15
    } else {
        5
    };
    let limit = Instant::now() + Duration::from_secs(limit);
    let deadline = until.map_or(limit, |end| end.min(limit));
    let mut output = Vec::new();
    let result = (|| -> Result<(bool, String)> {
        let mut finished = None;
        loop {
            for reader in [&mut stdout as &mut dyn Read, &mut stderr as &mut dyn Read] {
                let mut buffer = [0_u8; 4096];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            output.extend_from_slice(&buffer[..count]);
                            if output.len() > 64 * 1024 {
                                bail!("launchctl output exceeded its bound")
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            if let Some(status) = finished {
                return Ok((status, String::from_utf8(output)?));
            }
            if let Some(status) = child.try_wait()? {
                finished = Some(status.success());
                continue;
            }
            if Instant::now() >= deadline {
                bail!("launchctl did not finish. Refresh status before retrying.")
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
