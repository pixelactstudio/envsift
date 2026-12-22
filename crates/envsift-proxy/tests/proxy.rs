//! The proxy between a client and a server, both speaking TLS on this machine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::thread;
use std::time::{Duration, Instant};

use envsift_proxy::{Action, AskedHost, CompanyProxy, Places, ProxyConfig, Reason};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use support::{COMPANY_USER, Client, HOST, Lab, OTHER, PAUSE, header, message_frame};

fn bearer(key: &str) -> String {
    format!("Authorization: Bearer {key}\r\n")
}

#[test]
fn the_server_gets_the_real_key_and_the_program_never_does() {
    let lab = Lab::new();
    let answer = lab
        .client(HOST)
        .get(HOST, "/echo?page=2", &bearer(&lab.fake));

    let seen = lab.server.request();
    assert!(seen.starts_with("GET /echo?page=2 HTTP/1.1\r\n"), "{seen}");
    assert_eq!(
        header(&seen, "authorization"),
        Some(format!("Bearer {}", lab.real))
    );
    assert_eq!(header(&seen, "proxy-authorization"), None);

    // The server repeats the request in a header and in the body.
    assert_eq!(answer.status, 200);
    assert_eq!(
        header(&answer.head, "x-seen"),
        Some(format!("Bearer {}", lab.fake))
    );
    assert!(answer.body.contains(&lab.fake));
    assert!(!answer.body.contains(&lab.real));

    let event = lab.event(Action::Swapped, None);
    assert_eq!(event.host, HOST);
    assert_eq!(event.method, "GET");
    assert_eq!(event.path, "/echo", "without the query");
    assert_eq!(event.keys, ["PROVIDER_KEY"]);
    lab.event(Action::Hidden, None);
}

#[test]
fn other_hosts_only_see_the_fake() {
    let lab = Lab::new();
    lab.client(OTHER).get(OTHER, "/echo", &bearer(&lab.fake));
    let seen = lab.server.request();
    assert!(seen.contains(&lab.fake) && !seen.contains(&lab.real));
    let event = lab.event(Action::KeptFake, Some(Reason::WrongHost));
    assert_eq!((event.host.as_str(), event.path.as_str()), (OTHER, "/echo"));
}

#[test]
fn a_key_in_published_content_stays_fake() {
    let lab = Lab::new();
    let body = format!("{{\"title\":\"{}\"}}", lab.fake);
    let headers = bearer(&lab.fake);
    lab.client(HOST).post(HOST, "/echo", &headers, &body);
    let seen = lab.server.request();
    assert!(seen.contains(&format!("Bearer {}", lab.real)), "{seen}");
    assert!(seen.ends_with(&body), "{seen}");
}

#[test]
fn bodies_are_swapped_where_the_provider_wants_them() {
    let lab = Lab::anywhere();
    let mut client = lab.client(HOST);
    let body = format!("a=1&key={}&b=2", lab.fake);
    let answer = client.post(HOST, "/echo", "", &body);
    assert!(answer.body.ends_with(&body), "{answer:?}");
    let expected = format!("a=1&key={}&b=2", lab.real);
    assert!(lab.server.request().ends_with(&expected));

    // In chunks, with the key split over two of them.
    let (start, end) = lab.fake.split_at(11);
    client.send(
        format!(
            "POST /echo HTTP/1.1\r\nHost: {HOST}\r\nTransfer-Encoding: chunked\r\n\r\n\
             b\r\n{start}\r\n{:x}\r\n{end}\r\n0\r\n\r\n",
            end.len()
        )
        .as_bytes(),
    );
    assert!(client.answer().body.ends_with(&lab.fake));
    assert!(lab.server.requests()[1].ends_with(&lab.real));
}

#[test]
fn large_uploads_stream_through() {
    let lab = Lab::anywhere();
    let filler = "0123456789abcdef".repeat(64 * 1024);
    let body = format!("{filler}{}{filler}", lab.fake);
    let headers = "Expect: 100-continue\r\n";
    let mut client = lab.client(HOST);
    client.send(
        format!(
            "POST /echo HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: {}\r\n{headers}\r\n",
            body.len()
        )
        .as_bytes(),
    );
    assert!(client.head().starts_with("HTTP/1.1 100"));
    client.send(body.as_bytes());
    let answer = client.answer();
    assert!(
        answer.body.ends_with(&body),
        "the answer has the fake again"
    );
    let seen = lab.server.request();
    assert!(seen.ends_with(&format!("{filler}{}{filler}", lab.real)));
    // The connection is still good.
    assert_eq!(client.get(HOST, "/echo", "").status, 200);
}

#[test]
fn an_early_answer_reaches_the_program() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    let length = 256 * 1024;
    client.send(
        format!("POST /early HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: {length}\r\n\r\n")
            .as_bytes(),
    );
    client.send(&vec![b'x'; length / 2]);
    let answer = client.answer();
    assert_eq!((answer.status, answer.body.as_str()), (413, "stop"));
}

#[test]
fn every_way_to_end_an_answer_works() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    for path in ["/echo", "/chunked", "/chunked", "/echo", "/close"] {
        let answer = client.get(HOST, path, &bearer(&lab.fake));
        assert_eq!(answer.status, 200, "{path}");
        assert!(answer.body.contains(&lab.fake), "{path}: {answer:?}");
        assert!(!answer.body.contains(&lab.real), "{path}");
    }
    assert!(client.is_over());
    assert_eq!(lab.server.requests().len(), 5);
}

#[test]
fn events_arrive_when_they_are_sent() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    client.send(format!("GET /events HTTP/1.1\r\nHost: {HOST}\r\n\r\n").as_bytes());
    let started = Instant::now();
    assert!(client.head().starts_with("HTTP/1.1 200"));
    // The last byte could be the start of a key, and still must not wait for the next event.
    assert_eq!(client.read(17), "6\r\nfirst \r\n1\r\ns\r\n");
    assert!(started.elapsed() < PAUSE, "{:?}", started.elapsed());
    assert_eq!(client.read(16), "6\r\nsecond\r\n0\r\n\r\n");
}

#[test]
fn compressed_answers_are_declined_and_refused() {
    let lab = Lab::new();
    let headers = "Accept-Encoding: gzip, br\r\nRange: bytes=0-5\r\n";
    let answer = lab.client(HOST).get(HOST, "/gzip", headers);
    assert_eq!(answer.status, 502);
    assert!(answer.body.contains("compressed"), "{answer:?}");
    lab.event(Action::Refused, Some(Reason::CompressedAnswer));
    let seen = lab.server.request();
    assert_eq!(
        header(&seen, "accept-encoding"),
        Some("identity".to_owned())
    );
    assert_eq!(header(&seen, "range"), None);

    // Without a key at stake nothing changes.
    let answer = lab.client(OTHER).get(OTHER, "/gzip", headers);
    assert_eq!(answer.status, 200);
    let seen = &lab.server.requests()[1];
    assert_eq!(header(seen, "accept-encoding"), Some("gzip, br".to_owned()));
}

#[test]
fn a_connection_the_server_closed_is_replaced() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    for _ in 0..3 {
        let answer = client.get(HOST, "/bye", &bearer(&lab.fake));
        assert_eq!(answer.status, 200);
    }
    // A POST is not sent twice, so the proxy has to notice the closed connection first.
    for _ in 0..2 {
        thread::sleep(Duration::from_millis(100));
        assert_eq!(client.post(HOST, "/bye", "", "body").status, 200);
    }
}

#[test]
fn upgraded_connections_run_in_both_directions() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    let headers = format!(
        "Connection: Upgrade\r\nUpgrade: raw\r\n{}",
        bearer(&lab.fake)
    );
    client.send(format!("GET /raw HTTP/1.1\r\nHost: {HOST}\r\n{headers}\r\n").as_bytes());
    let head = client.head();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(header(&head, "upgrade"), Some("raw".to_owned()));
    for message in ["ping", "s", lab.real.as_str()] {
        client.send(message.as_bytes());
        let expected = message.replace(&lab.real, &lab.fake);
        assert_eq!(client.read(message.len()), expected);
    }
    let seen = lab.server.request();
    assert_eq!(
        header(&seen, "authorization"),
        Some(format!("Bearer {}", lab.real))
    );
}

/// Opens a WebSocket to `host`.
fn open_socket(lab: &Lab, host: &str) -> Client {
    let mut client = lab.client(host);
    client.send(
        format!(
            "GET /socket HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
        )
        .as_bytes(),
    );
    let head = client.head();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    client
}

#[test]
fn websocket_messages_carry_the_real_key_in_their_field_only() {
    let lab = Lab::with(Places::from_rule(&["message:token".to_owned()]), None, true);
    let mut client = open_socket(&lab, HOST);
    let seen = lab.server.request();
    assert_eq!(header(&seen, "sec-websocket-extensions"), None);

    let login = |key: &str| format!("{{\"op\":2,\"d\":{{\"token\":\"{key}\"}}}}");
    client.send(&message_frame(&login(&lab.fake), true));
    // The server repeats what it gets.
    assert_eq!(client.message(), login(&lab.fake));
    assert_eq!(lab.server.requests()[1], login(&lab.real));
    let event = lab.event(Action::Swapped, None);
    assert_eq!(
        (event.host.as_str(), event.path.as_str()),
        (HOST, "/socket")
    );
    lab.event(Action::Hidden, None);

    // Text that others may see.
    let status = format!("{{\"op\":3,\"name\":\"{}\"}}", lab.fake);
    client.send(&message_frame(&status, true));
    assert_eq!(client.message(), status);
    assert_eq!(lab.server.requests()[2], status);
    lab.event(Action::KeptFake, Some(Reason::WrongPlace));
}

#[test]
fn a_compressed_websocket_message_ends_the_connection() {
    let lab = Lab::anywhere();
    let mut client = open_socket(&lab, HOST);
    let mut frame = message_frame("not declared", true);
    frame[0] |= 0x40;
    client.send(&frame);
    assert!(client.is_over());
    lab.event(Action::Refused, Some(Reason::UnreadableMessage));
    assert_eq!(lab.server.requests().len(), 1);

    // Without a key at stake nothing changes.
    let mut client = open_socket(&lab, OTHER);
    let seen = &lab.server.requests()[1];
    assert!(header(seen, "sec-websocket-extensions").is_some());
    client.send(&message_frame(&lab.fake, true));
    assert_eq!(client.message(), lab.fake);
}

/// Sets the server up as the company proxy, with `user:password`.
fn behind_a_company_proxy(user: &str, change: impl FnOnce(&mut ProxyConfig)) -> Lab {
    Lab::changed(true, |config, address| {
        config.company_proxy = CompanyProxy::parse(&format!("http://{user}@{address}"));
        change(config);
    })
}

#[test]
fn a_company_proxy_only_sees_the_host() {
    let lab = behind_a_company_proxy(COMPANY_USER, |_| {});
    let answer = lab.client(HOST).get(HOST, "/echo", &bearer(&lab.fake));
    assert_eq!(answer.status, 200);
    let requests = lab.server.requests();
    assert!(requests[0].starts_with(&format!("CONNECT {HOST}:443 HTTP/1.1\r\n")));
    assert_eq!(header(&requests[0], "authorization"), None);
    let bearer = Some(format!("Bearer {}", lab.real));
    assert_eq!(header(&requests[1], "authorization"), bearer);
    assert_eq!(header(&requests[1], "proxy-authorization"), None);

    // Without encryption it gets the whole request, as proxies do.
    let request = format!(
        "GET http://{OTHER}/echo HTTP/1.1\r\nHost: {OTHER}\r\n{}\r\n",
        lab.credentials()
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let seen = &lab.server.requests()[2];
    assert!(seen.starts_with(&format!("GET http://{OTHER}:80/echo HTTP/1.1\r\n")));
    // Its own credentials, not the ones of this run.
    let user = header(seen, "proxy-authorization").unwrap();
    assert!(!lab.credentials().contains(&user), "{user}");
}

#[test]
fn a_company_proxy_that_says_no_is_named() {
    let lab = behind_a_company_proxy("ann:wrong", |_| {});
    let answer = lab.client(HOST).get(HOST, "/echo", &bearer(&lab.fake));
    assert_eq!(answer.status, 502);
    assert!(answer.body.contains("company proxy"), "{answer:?}");
    assert!(!answer.body.contains("wrong"), "{answer:?}");
    lab.event(Action::Refused, Some(Reason::CompanyProxy));
    let requests = lab.server.requests();
    assert!(requests.iter().all(|seen| seen.starts_with("CONNECT")));

    // Without encryption too. A 407 would look like an answer of the proxy of this run.
    let lab = behind_a_company_proxy("ann:wrong", |_| {});
    let request = format!(
        "GET http://{OTHER}/echo HTTP/1.1\r\nHost: {OTHER}\r\n{}\r\n",
        lab.credentials()
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    lab.event(Action::Refused, Some(Reason::CompanyProxy));
}

#[test]
fn some_hosts_do_not_go_through_the_company_proxy() {
    let lab = behind_a_company_proxy(COMPANY_USER, |config| {
        // A service without encryption that the user named, and an ordinary exception.
        config.secrets[0].hosts = vec![format!("http://{HOST}")];
        if let Some(proxy) = &mut config.company_proxy {
            proxy.no_proxy = OTHER.to_owned();
        }
    });
    let request = format!(
        "GET http://{HOST}/echo HTTP/1.1\r\nHost: {HOST}\r\n{}{}\r\n",
        lab.credentials(),
        bearer(&lab.fake)
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let seen = lab.server.request();
    assert!(seen.starts_with("GET /echo HTTP/1.1\r\n"), "{seen}");
    assert!(seen.contains(&lab.real));
    assert_eq!(header(&seen, "proxy-authorization"), None);

    assert_eq!(lab.client(OTHER).get(OTHER, "/echo", "").status, 200);
    let seen = &lab.server.requests()[1];
    assert!(seen.starts_with("GET /echo"), "{seen}");
}

#[test]
fn only_the_started_program_may_use_the_proxy() {
    let lab = Lab::new();
    let other = "Proxy-Authorization: Basic ZW52c2lmdDpub3BlCg==\r\n";
    for credentials in ["", other] {
        let request = format!("CONNECT {HOST}:443 HTTP/1.1\r\n{credentials}\r\n");
        let (_, answer) = lab.ask_proxy(&request);
        assert!(answer.starts_with("HTTP/1.1 407"), "{answer}");
        assert!(header(&answer, "proxy-authenticate").is_some());
        let request = format!("GET http://{OTHER}/ HTTP/1.1\r\n{credentials}\r\n");
        let (_, answer) = lab.ask_proxy(&request);
        assert!(answer.starts_with("HTTP/1.1 407"), "{answer}");
    }
    assert_eq!(lab.server.requests().len(), 0);
}

#[test]
fn a_connection_cannot_be_used_for_another_host() {
    let lab = Lab::new();
    // The tunnel is for the key's host, the request is not, and the other way round.
    for (host, asked) in [(HOST, OTHER), (OTHER, HOST)] {
        let answer = lab.client(host).get(asked, "/echo", &bearer(&lab.fake));
        assert_eq!(answer.status, 421);
    }
    let url = format!("https://{OTHER}/echo");
    let answer = lab.client(HOST).get(HOST, &url, &bearer(&lab.fake));
    assert_eq!(answer.status, 421);
    lab.event(Action::Refused, Some(Reason::HostMismatch));

    let twice = format!("Host: {OTHER}\r\n");
    assert_eq!(lab.client(HOST).get(HOST, "/echo", &twice).status, 421);

    // The TLS name differs from the tunnel.
    let (socket, _) = lab.tunnel(&format!("{OTHER}:443"));
    let root = CertificateDer::from_pem_file(lab.setting("NODE_EXTRA_CA_CERTS")).unwrap();
    assert!(Client::start(socket, HOST, root, &[]).is_err());
    assert_eq!(lab.server.requests().len(), 0);
}

#[test]
fn a_server_without_a_trusted_certificate_gets_nothing() {
    let lab = Lab::with(Places::anywhere(), None, false);
    let answer = lab.client(HOST).get(HOST, "/echo", &bearer(&lab.fake));
    assert_eq!(answer.status, 502);
    assert!(answer.body.contains("certificate"), "{answer:?}");
    lab.event(Action::Refused, Some(Reason::UntrustedServer));
    assert_eq!(lab.server.requests().len(), 0);
}

#[test]
fn keys_do_not_go_out_unencrypted() {
    let lab = Lab::new();
    let request = format!(
        "GET http://{HOST}/echo HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n{}{}\r\n",
        lab.credentials(),
        bearer(&lab.fake)
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let seen = lab.server.request();
    assert!(seen.starts_with("GET /echo HTTP/1.1\r\n"), "{seen}");
    assert!(seen.contains(&lab.fake) && !seen.contains(&lab.real));
    assert_eq!(header(&seen, "proxy-authorization"), None);
    lab.event(Action::KeptFake, Some(Reason::NotEncrypted));
}

#[test]
fn a_host_nobody_approved_gets_the_fake() {
    let lab = Lab::changed(true, |config, _| {
        let secret = &mut config.secrets[0];
        secret.hosts.clear();
        secret.asked_hosts = vec![AskedHost {
            host: HOST.to_owned(),
            variable: "PROVIDER_URL".to_owned(),
        }];
    });
    lab.client(HOST).get(HOST, "/echo", &bearer(&lab.fake));
    let seen = lab.server.request();
    assert!(seen.contains(&lab.fake) && !seen.contains(&lab.real));
    lab.event(Action::KeptFake, Some(Reason::NotApproved));
}

#[test]
fn a_local_service_nobody_approved_gets_the_fake() {
    let lab = Lab::changed(true, |config, address| {
        let secret = &mut config.secrets[0];
        secret.hosts.clear();
        secret.asked_hosts = vec![AskedHost {
            host: format!("http://{address}"),
            variable: "PROVIDER_URL".to_owned(),
        }];
    });
    // Otherwise nobody would notice that the key is needed there.
    assert_eq!(lab.setting("NO_PROXY"), "localhost,::1");
    let local = lab.server.address;
    let request = format!(
        "GET http://{local}/echo HTTP/1.1\r\nHost: {local}\r\n{}{}\r\n",
        lab.credentials(),
        bearer(&lab.fake)
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let seen = lab.server.request();
    assert!(seen.contains(&lab.fake) && !seen.contains(&lab.real));
    let event = lab.event(Action::KeptFake, Some(Reason::NotApproved));
    assert_eq!(event.host, local.to_string());
}

#[test]
fn a_local_service_the_user_named_gets_the_key() {
    let lab = Lab::changed(true, |config, address| {
        config.secrets[0].hosts = vec![format!("http://{address}")];
    });
    // Programs must not go around the proxy for it.
    assert_eq!(lab.setting("NO_PROXY"), "localhost,::1");
    let local = lab.server.address;
    let request = format!(
        "GET http://{local}/echo HTTP/1.1\r\nHost: {local}\r\n{}{}\r\n",
        lab.credentials(),
        bearer(&lab.fake)
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(lab.server.request().contains(&lab.real));
}

#[test]
fn local_services_are_out_of_reach() {
    let lab = Lab::new();
    let local = lab.server.address;
    let request = format!(
        "GET http://{local}/echo HTTP/1.1\r\nHost: {local}\r\n{}\r\n",
        lab.credentials()
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    lab.event(Action::Refused, Some(Reason::LocalAddress));
    assert_eq!(lab.server.requests().len(), 0);

    // Unless the user named it.
    let lab = Lab::with(Places::anywhere(), Some(vec!["127.0.0.1".to_owned()]), true);
    let local = lab.server.address;
    let request = format!(
        "GET http://{local}/echo HTTP/1.1\r\nHost: {local}\r\n{}\r\n",
        lab.credentials()
    );
    let (_, answer) = lab.ask_proxy(&request);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[test]
fn a_run_can_be_limited_to_some_hosts() {
    let allow = Some(vec![HOST.to_owned()]);
    let lab = Lab::with(Places::from_rule(&[]), allow, true);
    let (_, answer) = lab.tunnel(&format!("{OTHER}:443"));
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let event = lab.event(Action::Refused, Some(Reason::HostNotAllowed));
    assert_eq!(
        (event.host.as_str(), event.method.as_str()),
        (OTHER, "CONNECT")
    );
    assert_eq!(lab.client(HOST).get(HOST, "/echo", "").status, 200);
}

#[test]
fn http2_passes_unread_unless_a_key_is_at_stake() {
    let lab = Lab::new();
    // The certificate is the server's own, so the proxy did not open the connection.
    let root = || lab.server.authority.certificate().clone();
    let (socket, _) = lab.tunnel(&format!("{OTHER}:443"));
    let mut client = Client::start(socket, OTHER, root(), &[b"h2"]).unwrap();
    assert_eq!(client.get(OTHER, "/echo", "").status, 200);

    let (socket, _) = lab.tunnel(&format!("{HOST}:443"));
    assert!(Client::start(socket, HOST, root(), &[b"h2"]).is_err());
    lab.event(Action::Refused, Some(Reason::NeedsHttp2));
}

#[test]
fn stopping_ends_open_connections() {
    let lab = Lab::new();
    let mut client = lab.client(HOST);
    assert_eq!(client.get(HOST, "/echo", "").status, 200);
    let Lab { proxy, .. } = lab;
    proxy.stop();
    assert!(client.is_over());
}
