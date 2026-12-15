//! Opt-in process counters. No file handles or timers are held while disabled.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{Days, Local, NaiveDate, SecondsFormat};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;

use crate::backend::{report_error, AppEvent};

pub const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));
const INTERVAL: Duration = Duration::from_secs(300);
const HEADER: &str = "time,version,os,pid,session_start,event,elapsed_ms,read_bytes,write_bytes,cpu_percent,resident_bytes\n";

pub struct Recorder {
    enabled: bool,
    commands: UnboundedSender<Event>,
    task: JoinHandle<()>,
}

#[derive(Clone, Copy)]
enum Event {
    Startup,
    Enabled,
    Sample,
    Disabled,
    Exit,
}

impl Recorder {
    pub fn start(enabled: bool, events: UnboundedSender<AppEvent>) -> Self {
        Self::new(
            enabled && SUPPORTED,
            quota_core::default_data_dir().join("performance"),
            INTERVAL,
            events,
        )
    }

    fn new(
        enabled: bool,
        dir: PathBuf,
        interval: Duration,
        events: UnboundedSender<AppEvent>,
    ) -> Self {
        let (commands, mut rx) = mpsc::unbounded_channel();
        if enabled {
            let _ = commands.send(Event::Startup);
        }
        let task = tokio::spawn(async move {
            let mut session = Session::default();
            let mut active = false;
            loop {
                let event = if active {
                    match tokio::time::timeout(interval, rx.recv()).await {
                        Ok(command) => command.unwrap_or(Event::Exit),
                        Err(_) => Event::Sample,
                    }
                } else {
                    let Some(command) = rx.recv().await else {
                        return;
                    };
                    command
                };
                if matches!(event, Event::Startup | Event::Enabled) {
                    session = Session::default();
                }
                let path = dir.clone();
                let write = tokio::task::spawn_blocking(move || {
                    let result = session.record(&path, event);
                    (session, result)
                })
                .await;
                match write {
                    Ok((updated, result)) => {
                        session = updated;
                        if let Err(error) = result {
                            report_error(&events, format!("本地性能记录失败，{error}"));
                        }
                    }
                    Err(error) => {
                        report_error(&events, format!("本地性能记录已停止，{error}"));
                        return;
                    }
                }
                if matches!(event, Event::Exit) {
                    return;
                }
                active = !matches!(event, Event::Disabled);
            }
        });
        Self {
            enabled,
            commands,
            task,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if SUPPORTED && self.enabled != enabled {
            self.enabled = enabled;
            let _ = self.commands.send(if enabled {
                Event::Enabled
            } else {
                Event::Disabled
            });
        }
    }

    pub async fn shutdown(self) {
        // Drain queued switches before the final sample, even during a short run.
        drop(self.commands);
        let _ = self.task.await;
    }
}

struct Counters {
    read: u64,
    written: u64,
    cpu: Duration,
    resident: u64,
}

#[derive(Default)]
struct Session {
    start: Option<String>,
    previous: Option<(Instant, Counters)>,
    file_day: Option<NaiveDate>,
}

impl Session {
    fn record(&mut self, dir: &Path, event: Event) -> io::Result<()> {
        let counters = process_counters()?;
        let now = Instant::now();
        let local = Local::now();
        let day = local.date_naive();
        let timestamp = local.to_rfc3339_opts(SecondsFormat::Millis, false);
        let start = self.start.get_or_insert_with(|| timestamp.clone());
        let label = match event {
            Event::Startup => "startup",
            Event::Enabled => "enabled",
            Event::Sample => "sample",
            Event::Disabled => "disabled",
            Event::Exit => "exit",
        };
        let (elapsed, read, written, cpu) = match &self.previous {
            Some((last, before)) => {
                let elapsed = now.duration_since(*last);
                let cpu = counters.cpu.saturating_sub(before.cpu);
                let cores = std::thread::available_parallelism().map_or(1, usize::from);
                let percent = if elapsed.is_zero() {
                    String::new()
                } else {
                    format!(
                        "{:.3}",
                        100.0 * cpu.as_secs_f64() / elapsed.as_secs_f64() / cores as f64
                    )
                };
                (
                    elapsed.as_millis(),
                    counters.read.saturating_sub(before.read),
                    counters.written.saturating_sub(before.written),
                    percent,
                )
            }
            // Only include startup I/O if logging was already enabled at launch.
            None if matches!(event, Event::Startup) => {
                (0, counters.read, counters.written, String::new())
            }
            None => (0, 0, 0, String::new()),
        };
        let row = format!(
            "{timestamp},{},{},{},{start},{label},{elapsed},{read},{written},{cpu},{}\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::process::id(),
            counters.resident
        );
        let result = append(dir, day, &row);
        // Keep the last successful baseline on a transient write failure.
        if result.is_ok() || self.previous.is_none() {
            self.previous = Some((now, counters));
        }
        result?;
        if self.file_day != Some(day) {
            self.file_day = Some(day);
            prune(dir, day)?;
        }
        Ok(())
    }
}

fn append(dir: &Path, day: NaiveDate, row: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("ai-quota-{day}.csv")))?;
    if file.metadata()?.len() == 0 {
        file.write_all(HEADER.as_bytes())?;
    }
    file.write_all(row.as_bytes())
}

fn prune(dir: &Path, today: NaiveDate) -> io::Result<()> {
    let oldest = today - Days::new(29);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(date) = name
            .to_str()
            .and_then(|s| s.strip_prefix("ai-quota-"))
            .and_then(|s| s.strip_suffix(".csv"))
            .and_then(|s| s.parse::<NaiveDate>().ok())
        else {
            continue;
        };
        if date < oldest
            && name == format!("ai-quota-{date}.csv").as_str()
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn process_counters() -> io::Result<Counters> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
    };

    fn cpu_time(time: FILETIME) -> Duration {
        let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Duration::from_nanos(ticks * 100)
    }

    // SAFETY: All outputs are writable plain Win32 structs. The pseudo-handle
    // belongs to this process and never needs to be closed.
    unsafe {
        let process = GetCurrentProcess();
        let mut io: IO_COUNTERS = std::mem::zeroed();
        let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        memory.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut created = std::mem::zeroed();
        let mut exited = std::mem::zeroed();
        let mut kernel = std::mem::zeroed();
        let mut user = std::mem::zeroed();
        if GetProcessIoCounters(process, &mut io) == 0
            || GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) == 0
            || K32GetProcessMemoryInfo(process, &mut memory, memory.cb) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Counters {
            read: io.ReadTransferCount,
            written: io.WriteTransferCount,
            cpu: cpu_time(kernel) + cpu_time(user),
            resident: memory.WorkingSetSize as u64,
        })
    }
}

#[cfg(target_os = "macos")]
fn process_counters() -> io::Result<Counters> {
    fn cpu_time(time: libc::timeval) -> Duration {
        Duration::new(time.tv_sec as u64, time.tv_usec as u32 * 1000)
    }

    // SAFETY: RUSAGE_INFO_V2 selects exactly the buffer layout we pass.
    // getrusage returns CPU time in seconds and microseconds on both Mac architectures.
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        if libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        ) != 0
            || libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let info = info.assume_init();
        let usage = usage.assume_init();
        Ok(Counters {
            read: info.ri_diskio_bytesread,
            written: info.ri_diskio_byteswritten,
            cpu: cpu_time(usage.ru_utime) + cpu_time(usage.ru_stime),
            resident: info.ri_resident_size,
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn process_counters() -> io::Result<Counters> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn off_by_default_does_not_create_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("performance");
        let (events, _) = mpsc::unbounded_channel();
        Recorder::new(false, dir.clone(), INTERVAL, events)
            .shutdown()
            .await;
        assert!(!dir.exists());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn switches_and_restarts_append_separate_intervals() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("performance");
        let (events, mut errors) = mpsc::unbounded_channel();
        let mut recorder = Recorder::new(false, dir.clone(), INTERVAL, events.clone());
        recorder.set_enabled(true);
        recorder.set_enabled(true);
        recorder.set_enabled(false);
        recorder.set_enabled(true);
        recorder.shutdown().await;
        Recorder::new(true, dir.clone(), INTERVAL, events)
            .shutdown()
            .await;
        assert!(errors.try_recv().is_err());

        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        let mut labels = Vec::new();
        for file in files {
            let csv = fs::read_to_string(file).unwrap();
            for line in csv.strip_prefix(HEADER).unwrap().lines() {
                let fields: Vec<_> = line.split(',').collect();
                assert_eq!(fields.len(), 11);
                assert!(fields[10].parse::<u64>().unwrap() > 0);
                if fields[5] == "enabled" {
                    assert_eq!(&fields[6..10], &["0", "0", "0", ""]);
                }
                labels.push(fields[5].to_string());
            }
        }
        assert_eq!(
            labels,
            ["enabled", "disabled", "enabled", "exit", "startup", "exit"]
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timer_captures_io_once_and_flushes_before_shutdown_returns() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("performance");
        let (events, _) = mpsc::unbounded_channel();
        let recorder = Recorder::new(true, dir.clone(), Duration::from_millis(20), events);
        let file = dir.join(format!("ai-quota-{}.csv", Local::now().date_naive()));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !fs::read_to_string(&file)
                .unwrap_or_default()
                .contains(",sample,")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let payload = temp.path().join("test.bin");
        fs::write(&payload, [1; 8192]).unwrap();
        assert_eq!(fs::read(payload).unwrap().len(), 8192);
        recorder.shutdown().await;
        let csv = fs::read_to_string(file).unwrap();
        let mut read = 0;
        let mut written = 0;
        for line in csv.lines().skip(2) {
            let fields: Vec<_> = line.split(',').collect();
            read += fields[7].parse::<u64>().unwrap();
            written += fields[8].parse::<u64>().unwrap();
            assert!(fields[9].parse::<f64>().unwrap() >= 0.0);
        }
        assert!(read >= 8192 && written >= 8192);
        assert!(csv.lines().last().unwrap().contains(",exit,"));
    }

    #[test]
    fn retention_only_removes_own_files_older_than_thirty_calendar_days() {
        let dir = tempfile::tempdir().unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let expired = today - Days::new(30);
        let oldest = today - Days::new(29);
        append(dir.path(), expired, "old\n").unwrap();
        append(dir.path(), oldest, "keep\n").unwrap();
        let unrelated = dir.path().join(format!("{expired}.csv"));
        fs::write(&unrelated, "user data").unwrap();
        prune(dir.path(), today).unwrap();
        assert!(!dir.path().join(format!("ai-quota-{expired}.csv")).exists());
        assert!(dir.path().join(format!("ai-quota-{oldest}.csv")).exists());
        assert!(unrelated.exists());
    }
}
