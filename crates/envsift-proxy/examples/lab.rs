//! Runs a command through the proxy against stand-in servers on this machine, to try real
//! programs and to measure without a provider.
//!
//! ```sh
//! KEY=made-up lab ca.pem api.lab.test=127.0.0.1:8443 KEY=api.lab.test -- curl https://api.lab.test
//! ```
//!
//! The arguments are the certificate the servers use, their hosts and addresses, and the
//! variable with the key and the host it is for. `--stop-after MILLISECONDS` stops the proxy
//! while the command still runs, `--company-proxy ADDRESS` puts another proxy in front, and
//! `--quiet` hides the events.

use std::env;
use std::error::Error;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, Instant};

use envsift_proxy::{CompanyProxy, FakeSecret, ProxyConfig, Testing, start};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let root = CertificateDer::from_pem_file(args.next().ok_or("certificate file missing")?)?;
    let mut resolve = Vec::new();
    for pair in args.next().ok_or("hosts missing")?.split(',') {
        let (host, address) = pair.split_once('=').ok_or("host=address")?;
        resolve.push((host.to_owned(), address.parse()?));
    }
    let secret = args.next().ok_or("NAME=HOST missing")?;
    let (name, host) = secret.split_once('=').ok_or("name=host")?;
    let mut stop_after = None;
    let mut company_proxy = None;
    let mut quiet = false;
    while let Some(arg) = args.next().filter(|arg| arg != "--") {
        match arg.as_str() {
            "--stop-after" => stop_after = Some(args.next().ok_or("time missing")?.parse()?),
            "--company-proxy" => {
                let address = args.next().ok_or("address missing")?;
                company_proxy = Some(CompanyProxy::parse(&address).ok_or("not a proxy")?);
            }
            "--quiet" => quiet = true,
            other => return Err(other.into()),
        }
    }
    let real = env::var(name)?;
    let secret = FakeSecret::new(name, &real, vec![host.to_owned()]).ok_or("too short")?;
    let mut command = Command::new(args.next().ok_or("command missing")?);
    command.args(args).env(name, &secret.fake);
    let started = Instant::now();
    let proxy = start(ProxyConfig {
        secrets: vec![secret],
        allow_hosts: None,
        company_proxy,
        cache_dir: env::var_os("HOME").map(|home| Path::new(&home).join(".cache/envsift")),
        on_event: Some(Box::new(move |event| {
            if !quiet {
                eprintln!("proxy: {event}");
            }
        })),
        testing: Testing {
            roots: vec![root.to_vec()],
            resolve,
        },
    })?;
    eprintln!("lab: started in {:?}", started.elapsed());
    let settings = proxy.child_env(&|name| env::var(name).ok());
    let mut child = command.envs(settings).spawn()?;
    if let Some(time) = stop_after {
        thread::sleep(Duration::from_millis(time));
        let stopping = Instant::now();
        proxy.stop();
        eprintln!("lab: stopped in {:?}", stopping.elapsed());
        child.wait()?;
        return Ok(ExitCode::SUCCESS);
    }
    let status = child.wait()?;
    proxy.stop();
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Ok(ExitCode::from(code.unwrap_or(1)))
}
