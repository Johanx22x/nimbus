// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Win32 wrappers on a real Windows (CI's windows job).

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::acl::rights;
use super::ffi::{InstancePipe, Job, Pipe, connect_instance, current_user_sid, file_security};

/// A pipe name of this test run's own.
fn name(test: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "nimbus-test-{test}-{}-{}-{nanos}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn pair(test: &str) -> (Pipe, Pipe) {
    let (ours, theirs) = Pipe::pair(&name(test)).unwrap();
    (ours, Pipe::from_handle(theirs).unwrap())
}

fn read_exact(pipe: &mut Pipe, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    pipe.read_exact(&mut out).unwrap();
    out
}

#[test]
fn bytes_cross_both_ways() {
    let (mut ours, mut theirs) = pair("both");
    ours.write_all(b"to mpv\n").unwrap();
    assert_eq!(read_exact(&mut theirs, 7), b"to mpv\n");
    theirs.write_all(b"to us\n").unwrap();
    assert_eq!(read_exact(&mut ours, 6), b"to us\n");
}

#[test]
fn a_pending_read_does_not_hold_up_a_write() {
    // The reason the pipe is overlapped: on a synchronous handle the
    // reader's pending ReadFile would block this write until mpv wrote.
    let (ours, mut theirs) = pair("duplex");
    let mut reader = ours.try_clone().unwrap();
    let (tx, rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let mut buf = [0u8; 4];
        let n = reader.read(&mut buf).unwrap();
        tx.send(buf[..n].to_vec()).unwrap();
    });
    thread::sleep(Duration::from_millis(100));
    let mut writer = ours.try_clone().unwrap();
    let (done_tx, done) = mpsc::channel();
    thread::spawn(move || {
        writer.write_all(b"ping").unwrap();
        done_tx.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(2))
        .expect("the write waited on the pending read");
    assert_eq!(read_exact(&mut theirs, 4), b"ping");
    theirs.write_all(b"pong").unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), b"pong");
    thread.join().unwrap();
}

#[test]
fn closing_ends_a_pending_read() {
    let (ours, _theirs) = pair("close");
    let mut reader = ours.try_clone().unwrap();
    let thread = thread::spawn(move || reader.read(&mut [0u8; 16]).unwrap());
    thread::sleep(Duration::from_millis(100));
    ours.close();
    let start = Instant::now();
    assert_eq!(thread.join().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_secs(2));
    // Later operations end at once too.
    let mut again = ours.try_clone().unwrap();
    assert_eq!(again.read(&mut [0u8; 16]).unwrap(), 0);
    assert!(again.write(b"x").is_err());
}

#[test]
fn the_other_end_going_is_the_end_of_the_stream() {
    let (mut ours, theirs) = pair("gone");
    drop(theirs);
    assert_eq!(ours.read(&mut [0u8; 16]).unwrap(), 0);
    assert!(ours.write_all(b"x").is_err());
}

#[test]
fn a_write_nobody_reads_times_out() {
    let (mut ours, _theirs) = pair("timeout");
    ours.set_write_timeout(Some(Duration::from_millis(200)));
    let chunk = vec![0u8; 64 * 1024];
    let start = Instant::now();
    let error = loop {
        if let Err(e) = ours.write_all(&chunk) {
            break e;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "never blocked");
    };
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[test]
fn the_pipe_takes_no_other_client_and_cannot_be_made_twice() {
    let name = name("single");
    let (_ours, _theirs) = Pipe::pair(&name).unwrap();
    let path = format!(r"\\.\pipe\{name}");
    assert!(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .is_err(),
        "a second client connected"
    );
    assert!(Pipe::pair(&name).is_err(), "the name was made twice");
}

#[test]
fn bad_pipe_names_are_refused() {
    for bad in ["", "a\\b", "a/b", "a b", "ä", &"a".repeat(101)] {
        assert!(Pipe::pair(bad).is_err(), "{bad:?}");
    }
}

fn system32(program: &str) -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot is set");
    std::path::Path::new(&root).join("System32").join(program)
}

fn wait_for(child: &mut std::process::Child, within: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

fn long_ping() -> Command {
    let mut command = Command::new(system32("PING.EXE"));
    command
        .args(["-n", "60", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[test]
fn closing_the_job_kills_its_process() {
    let job = Job::new().unwrap();
    let mut child = long_ping().spawn().unwrap();
    job.assign(&child).unwrap();
    assert_eq!(job.active_processes().unwrap(), 1);
    drop(job);
    let status = wait_for(&mut child, Duration::from_secs(5));
    if status.is_none() {
        let _ = child.kill();
    }
    assert!(status.is_some(), "the process outlived its job");
}

#[test]
fn terminating_the_job_ends_it_with_the_code() {
    let job = Job::new().unwrap();
    let mut child = long_ping().spawn().unwrap();
    job.assign(&child).unwrap();
    job.terminate(7).unwrap();
    let status = wait_for(&mut child, Duration::from_secs(5)).expect("still running");
    assert_eq!(status.code(), Some(7));
    assert_eq!(job.active_processes().unwrap(), 0);
}

#[test]
fn a_process_in_the_job_cannot_start_another() {
    // cmd.exe waits for a line on its input (a built-in, no child), so it
    // is in the job before it tries to start ping.exe; the job's
    // one-process limit refuses that, and cmd fails at once instead of
    // pinging for a minute.
    let job = Job::new().unwrap();
    let mut child = Command::new(system32("cmd.exe"))
        .args(["/d", "/c", "set /p line= & PING.EXE -n 60 127.0.0.1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    job.assign(&child).unwrap();
    child.stdin.take().unwrap().write_all(b"go\r\n").unwrap();
    let status = wait_for(&mut child, Duration::from_secs(20));
    if status.is_none() {
        let _ = job.terminate(1);
    }
    let status = status.expect("cmd.exe started a child inside the job");
    assert!(!status.success());
}

#[test]
fn this_users_sid_reads() {
    let sid = current_user_sid().unwrap();
    assert!(sid.starts_with("S-1-5-"), "{sid}");
}

#[test]
fn a_system_binary_is_trusted_and_owned() {
    let me = current_user_sid().unwrap();
    let security = file_security(&system32("cmd.exe")).unwrap();
    assert_eq!(security.untrusted(&me, rights::FILE_CHANGE), None);
    let folder = file_security(&system32("")).unwrap();
    assert_eq!(folder.untrusted(&me, rights::FOLDER_CHANGE), None);
}

#[test]
fn a_users_own_file_is_theirs() {
    let me = current_user_sid().unwrap();
    let path = std::env::temp_dir().join(name("own"));
    std::fs::write(&path, b"x").unwrap();
    let security = file_security(&path);
    let _ = std::fs::remove_file(&path);
    let security = security.unwrap();
    assert!(
        security.owner.eq_ignore_ascii_case(&me) || security.owner == crate::acl::ADMINISTRATORS,
        "{security:?}"
    );
    assert!(security.dacl.is_some());
}

#[test]
fn an_instance_pipe_is_made_once_and_free_again_after() {
    let name = name("instance-once");
    let first = InstancePipe::create(&name)
        .unwrap()
        .expect("the first makes it");
    assert!(
        InstancePipe::create(&name).unwrap().is_none(),
        "a second must find it taken"
    );
    drop(first);
    assert!(InstancePipe::create(&name).unwrap().is_some());
}

#[test]
fn a_launch_reaches_the_instance_and_the_next_one_too() {
    let name = name("instance-talk");
    let server = std::sync::Arc::new(InstancePipe::create(&name).unwrap().unwrap());
    let serving = std::sync::Arc::clone(&server);
    let (tx, rx) = mpsc::channel();
    let accepts = thread::spawn(move || {
        while let Some(mut client) = serving.accept().unwrap() {
            let mut got = [0u8; 5];
            client.read_exact(&mut got).unwrap();
            client.write_all(b"ok").unwrap();
            tx.send(got).unwrap();
        }
    });
    for message in [b"one!!", b"two!!"] {
        let mut client = connect_instance(&name, Duration::from_secs(5)).unwrap();
        client.write_all(message).unwrap();
        assert_eq!(read_exact(&mut client, 2), b"ok");
        assert_eq!(&rx.recv_timeout(Duration::from_secs(5)).unwrap(), message);
    }
    server.stop();
    accepts.join().unwrap();
}

#[test]
fn no_instance_is_not_found() {
    let error = connect_instance(&name("instance-none"), Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn stop_ends_a_pending_accept() {
    let server = std::sync::Arc::new(
        InstancePipe::create(&name("instance-stop"))
            .unwrap()
            .unwrap(),
    );
    let serving = std::sync::Arc::clone(&server);
    let accepts = thread::spawn(move || serving.accept().unwrap().is_none());
    thread::sleep(Duration::from_millis(100));
    server.stop();
    assert!(accepts.join().unwrap(), "stopped, not connected");
}

#[test]
fn a_client_that_sends_nothing_times_out_the_read() {
    let name = name("instance-silent");
    let server = InstancePipe::create(&name).unwrap().unwrap();
    let _client = connect_instance(&name, Duration::from_secs(5)).unwrap();
    let mut connection = server.accept().unwrap().unwrap();
    connection.set_read_timeout(Some(Duration::from_millis(200)));
    let start = Instant::now();
    let error = connection.read(&mut [0u8; 8]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn instance_names_are_checked() {
    for bad in ["", "has space", "back\\slash", &"x".repeat(201)] {
        assert!(InstancePipe::create(bad).is_err(), "{bad:?}");
        assert!(connect_instance(bad, Duration::ZERO).is_err(), "{bad:?}");
    }
}

#[test]
fn the_animation_setting_reads() {
    // Either value is right: the call is made and its answer read.
    super::animations_on().unwrap();
}
