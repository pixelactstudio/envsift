//! Runs a command with fake keys, to try the proxy without the CLI.
//!
//! ```sh
//! cargo run -p envsift-proxy --example with_fake_keys -- \
//!     STRIPE_SECRET_KEY -- sh -c 'curl https://api.stripe.com/v1/balance -u $STRIPE_SECRET_KEY:'
//! ```
//!
//! The names before `--` are variables of the current environment. What the proxy does is
//! printed to stderr.

use std::env;
use std::error::Error;
use std::io;
use std::process::{Command, ExitCode};

use envsift_proxy::{Plan, ProxyConfig, plan, start};

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let names: Vec<String> = args.by_ref().take_while(|arg| arg != "--").collect();
    let program = args
        .next()
        .ok_or("usage: with_fake_keys NAME... -- COMMAND...")?;
    let mut command = Command::new(program);
    command.args(args);

    let mut config = ProxyConfig {
        on_event: Some(Box::new(|event| eprintln!("proxy: {event}"))),
        ..ProxyConfig::default()
    };
    for name in names {
        match plan(&name, &env::var(&name)?, &|other| env::var(other).ok()) {
            Plan::Fake(mut secret) => {
                for asked in secret.asked_hosts.clone() {
                    eprint!("proxy: may {name} go to {asked}? [y/N] ");
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer)?;
                    if answer.trim() == "y" {
                        secret.approve(&asked.host);
                    }
                }
                eprintln!("proxy: {name} is fake, for {}", secret.hosts.join(", "));
                command.env(name, &secret.fake);
                config.secrets.push(secret);
            }
            Plan::Keep(why) => {
                eprintln!("proxy: {name} is not passed on. {}", why.explain());
                command.env_remove(name);
            }
        }
    }

    let proxy = start(config)?;
    let status = command.envs(proxy.child_env()).status()?;
    proxy.stop();
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Ok(ExitCode::from(code.unwrap_or(1)))
}
