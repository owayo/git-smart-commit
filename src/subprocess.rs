use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

/// 子プロセスの終了と入出力の完了を、同じ期限まで待つ。
///
/// 子が終了しても、起動した別プロセスがパイプを引き継いでいれば EOF は来ない。
/// 期限後は直接の子を回収し、パイプのクローズに短い猶予を与えてから呼び出し元に戻る。
pub(crate) fn wait_for_process(
    child: &mut Child,
    timeout: Duration,
    io_finished: impl Fn() -> bool,
) -> io::Result<Option<ExitStatus>> {
    const POLL_INTERVAL: Duration = Duration::from_millis(25);
    const CLEANUP_GRACE: Duration = Duration::from_millis(100);

    let start = Instant::now();
    let result = (|| {
        let mut status = None;
        loop {
            if status.is_none() {
                status = child.try_wait()?;
            }
            if status.is_some() && io_finished() {
                return Ok(status);
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Ok(None);
            }
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    })();

    if !matches!(result, Ok(Some(_))) {
        if child.kill().is_ok() {
            let _ = child.wait();
        } else {
            let _ = child.try_wait();
        }
        let cleanup_start = Instant::now();
        while !io_finished() && cleanup_start.elapsed() < CLEANUP_GRACE {
            thread::sleep(POLL_INTERVAL);
        }
    }
    result
}
