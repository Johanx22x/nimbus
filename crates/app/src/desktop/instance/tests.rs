// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Two instances on a private session bus (`dbus-daemon`, which CI
//! installs), so these tests never touch the user's session.

use std::{
    io::{BufRead, BufReader},
    os::unix::fs::DirBuilderExt,
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    time::Duration,
};

use domain::product;

use super::*;

/// A private `dbus-daemon`, stopped (by its PID) when dropped.
struct PrivateBus {
    child: Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl PrivateBus {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("bus.conf");
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                dir.path().display()
            ),
        )
        .unwrap();
        let mut child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is required for these tests (package: dbus)");
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            child,
            address: address.trim().to_owned(),
            _dir: dir,
        }
    }

    fn config(&self, runtime_dir: Option<PathBuf>) -> InstanceConfig {
        InstanceConfig {
            app_id: product::APP_ID.to_owned(),
            bus: Bus::Address(self.address.clone()),
            runtime_dir,
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn channel_sink() -> (EventSink, mpsc::Receiver<InstanceEvent>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    (
        Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        }),
        rx,
    )
}

fn next(events: &mpsc::Receiver<InstanceEvent>) -> InstanceEvent {
    events
        .recv_timeout(Duration::from_secs(5))
        .expect("no event reached the running instance")
}

fn login_link() -> String {
    format!(
        "{}://auth#access_token=fictional&state=abc",
        product::URI_SCHEME
    )
}

#[test]
fn a_second_instance_hands_its_links_over_the_bus_and_exits() {
    let bus = PrivateBus::start();
    let runtime = tempfile::tempdir().unwrap();
    let config = bus.config(Some(runtime.path().to_owned()));

    let (sink, events) = channel_sink();
    let Startup::Primary(primary) = start(&config, Request::default(), &sink).unwrap() else {
        panic!("the first instance must be primary");
    };
    assert!(primary.owns_bus_name());
    assert!(primary.serves_socket());
    assert!(matches!(next(&events), InstanceEvent::Activate { .. }));

    // The second launch gets another runtime directory, so only the bus
    // can carry its request.
    let other_runtime = tempfile::tempdir().unwrap();
    let (other_sink, other_events) = channel_sink();
    let request = Request {
        uris: vec![login_link(), "https://elsewhere/".into()],
        activation_token: Some("launch-token".into()),
    };
    assert!(matches!(
        start(
            &bus.config(Some(other_runtime.path().to_owned())),
            request,
            &other_sink
        )
        .unwrap(),
        Startup::HandedOff
    ));

    match next(&events) {
        InstanceEvent::Open {
            uris,
            rejected,
            activation_token,
        } => {
            assert_eq!(uris.len(), 1);
            assert_eq!(uris[0].expose(), login_link());
            assert_eq!(rejected, [UriError::WrongScheme]);
            assert_eq!(activation_token.as_deref(), Some("launch-token"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        other_events.try_recv().is_err(),
        "the second instance must not handle the request itself"
    );
}

#[test]
fn a_plain_second_launch_activates_the_first() {
    let bus = PrivateBus::start();
    let config = bus.config(None);
    let (sink, events) = channel_sink();
    let Startup::Primary(_primary) = start(&config, Request::default(), &sink).unwrap() else {
        panic!("the first instance must be primary");
    };
    let _ = next(&events);
    let (other_sink, _) = channel_sink();
    assert!(matches!(
        start(&config, Request::default(), &other_sink).unwrap(),
        Startup::HandedOff
    ));
    assert!(matches!(next(&events), InstanceEvent::Activate { .. }));
}

#[test]
fn the_name_is_free_again_after_the_first_instance_exits() {
    let bus = PrivateBus::start();
    let config = bus.config(None);
    let (sink, _events) = channel_sink();
    let first = start(&config, Request::default(), &sink).unwrap();
    assert!(matches!(first, Startup::Primary(_)));
    drop(first);
    let (sink, _events) = channel_sink();
    assert!(matches!(
        start(&config, Request::default(), &sink).unwrap(),
        Startup::Primary(_)
    ));
}

#[test]
fn without_a_bus_the_socket_hands_over() {
    let runtime = tempfile::tempdir().unwrap();
    let config = InstanceConfig {
        app_id: product::APP_ID.to_owned(),
        bus: Bus::None,
        runtime_dir: Some(runtime.path().to_owned()),
    };
    let (sink, events) = channel_sink();
    let Startup::Primary(primary) = start(&config, Request::default(), &sink).unwrap() else {
        panic!("the first instance must be primary");
    };
    assert!(!primary.owns_bus_name());
    let _ = next(&events);

    let (other_sink, _) = channel_sink();
    let request = Request {
        uris: vec![login_link()],
        activation_token: None,
    };
    assert!(matches!(
        start(&config, request, &other_sink).unwrap(),
        Startup::HandedOff
    ));
    assert!(matches!(next(&events), InstanceEvent::Open { uris, .. } if uris.len() == 1));
}

#[test]
fn a_launch_with_a_bus_finds_a_bus_less_instance_through_the_socket() {
    let runtime = tempfile::tempdir().unwrap();
    let no_bus = InstanceConfig {
        app_id: product::APP_ID.to_owned(),
        bus: Bus::None,
        runtime_dir: Some(runtime.path().to_owned()),
    };
    let (sink, events) = channel_sink();
    let _primary = start(&no_bus, Request::default(), &sink).unwrap();
    let _ = next(&events);

    let bus = PrivateBus::start();
    let (other_sink, _) = channel_sink();
    let outcome = start(
        &bus.config(Some(runtime.path().to_owned())),
        Request::default(),
        &other_sink,
    )
    .unwrap();
    assert!(matches!(outcome, Startup::HandedOff));
    assert!(matches!(next(&events), InstanceEvent::Activate { .. }));
}

#[test]
fn the_interface_matches_the_freedesktop_signatures() {
    let bus = PrivateBus::start();
    let config = bus.config(None);
    let (sink, _events) = channel_sink();
    let _primary = start(&config, Request::default(), &sink).unwrap();

    let client = connect(&config.bus).unwrap().unwrap();
    let reply = client
        .call_method(
            Some(product::APP_ID),
            object_path(product::APP_ID).as_str(),
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
        )
        .unwrap();
    let xml: String = reply.body().deserialize().unwrap();
    let compact: String = xml.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in [
        r#"<interface name="org.freedesktop.Application">"#,
        r#"<method name="Activate"> <arg name="platform_data" type="a{sv}" direction="in"/>"#,
        r#"<method name="Open"> <arg name="uris" type="as" direction="in"/> <arg name="platform_data" type="a{sv}" direction="in"/>"#,
        r#"<method name="ActivateAction"> <arg name="action_name" type="s" direction="in"/> <arg name="parameter" type="av" direction="in"/>"#,
    ] {
        assert!(
            compact.contains(expected),
            "missing {expected} in {compact}"
        );
    }
}

#[test]
fn object_paths_follow_the_specification() {
    assert_eq!(object_path("org.example.My-App"), "/org/example/My_App");
}

#[test]
fn a_launch_that_finds_the_last_instance_quitting_runs_itself() {
    let bus = PrivateBus::start();
    let runtime = tempfile::tempdir().unwrap();
    // An instance in the middle of quitting: its bus name is gone, its
    // socket too, but it still holds the lock for a moment.
    let dir = runtime.path().join(product::BINARY);
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let lock = std::fs::File::create(dir.join("instance.lock")).unwrap();
    lock.try_lock().unwrap();
    let quitting = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        drop(lock);
    });

    let (sink, events) = channel_sink();
    let started = start(
        &bus.config(Some(runtime.path().to_owned())),
        Request::default(),
        &sink,
    );
    quitting.join().unwrap();
    let Ok(Startup::Primary(primary)) = started else {
        panic!("the launch must become the running instance");
    };
    assert!(primary.owns_bus_name());
    assert!(primary.serves_socket());
    assert!(matches!(next(&events), InstanceEvent::Activate { .. }));
}

#[test]
fn an_open_call_with_too_many_links_is_refused() {
    let bus = PrivateBus::start();
    let config = bus.config(None);
    let (sink, events) = channel_sink();
    let _primary = start(&config, Request::default(), &sink).unwrap();
    assert!(matches!(next(&events), InstanceEvent::Activate { .. }));

    let client = connect(&config.bus).unwrap().unwrap();
    let open = |count: usize| {
        let uris = vec![login_link(); count];
        let platform_data: HashMap<&str, Value<'_>> = HashMap::new();
        client.call_method(
            Some(product::APP_ID),
            object_path(product::APP_ID).as_str(),
            Some(INTERFACE),
            "Open",
            &(uris, platform_data),
        )
    };
    let refused = open(MAX_LINKS + 1).expect_err("the call must be refused");
    assert!(refused.to_string().contains("InvalidArgs"), "{refused}");
    open(MAX_LINKS).expect("the limit itself is allowed");
    match next(&events) {
        InstanceEvent::Open { uris, .. } => assert_eq!(uris.len(), MAX_LINKS),
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        events.try_recv().is_err(),
        "the refused call reached the app"
    );
}
