//! `bilinux --api-selftest` — headless API checks. Prints no credential values.

use anyhow::Context;
use bili_api::{Client, ClientConfig, Session, SessionStore};
use gtk4::glib;
use serde::Deserialize;

const DANMU_ROOM: &str = "1";

#[derive(Deserialize)]
struct Ignore {}

pub async fn run(force_refresh: bool) -> anyhow::Result<glib::ExitCode> {
    let client = Client::new(ClientConfig::default()).context("create bili-api client")?;
    if let Err(e) = client.init().await {
        tracing::warn!(error = %e, "client init reported an error; continuing checks");
    }

    // Read the stored session up front so `nav` reflects it (`login=yes` after
    // B6/B10). The keyring line itself is printed in its usual place below.
    let stored = SessionStore::load().await;
    if let Ok(Some(s)) = &stored {
        client.load_session(s);
    }

    let mut failed = false;
    failed |= !check_ok("buvid", client.has_cookie("buvid3"), "no buvid3 cookie");
    failed |= !check_ok(
        "ticket",
        client.has_cookie("bili_ticket"),
        "no bili_ticket cookie",
    );

    let wbi_url = format!(
        "{}/xlive/web-room/v1/index/getDanmuInfo",
        client.config().live_api_base
    );
    match client
        .get_signed::<Ignore>(
            &wbi_url,
            &[
                ("id", DANMU_ROOM.to_owned()),
                ("type", "0".to_owned()),
                ("web_location", "444.8".to_owned()),
            ],
        )
        .await
    {
        Ok(_) => println!("selftest wbi ok"),
        Err(e) => {
            println!("selftest wbi fail {e}");
            failed = true;
        }
    }

    match client.nav().await {
        Ok(nav) => {
            let login = if nav.is_login { "yes" } else { "no" };
            println!("selftest nav ok login={login}");
        }
        Err(e) => {
            println!("selftest nav fail {e}");
            failed = true;
        }
    }

    match client.home_feed(1, 12).await {
        Ok(items) => {
            let n = items.len();
            println!("selftest feed n={n}");
            if n == 0 {
                failed = true;
            }
        }
        Err(e) => {
            println!("selftest feed fail {e}");
            failed = true;
        }
    }

    match &stored {
        Ok(Some(s)) if !s.dede_user_id().is_empty() => {
            println!("selftest keyring ok session=yes");
        }
        Ok(Some(_)) => {
            println!("selftest keyring fail session present but DedeUserID missing");
            failed = true;
        }
        Ok(None) => println!("selftest keyring ok session=no"),
        Err(e) => {
            println!("selftest keyring fail {e}");
            failed = true;
        }
    }

    if force_refresh {
        failed |= !run_refresh(&client, stored.ok().flatten()).await;
    } else {
        println!("selftest refresh skipped");
    }

    if failed {
        println!("RESULT selftest FAIL");
        Ok(glib::ExitCode::FAILURE)
    } else {
        println!("RESULT selftest PASS");
        Ok(glib::ExitCode::SUCCESS)
    }
}

fn check_ok(name: &str, ok: bool, reason: &str) -> bool {
    if ok {
        println!("selftest {name} ok");
        true
    } else {
        println!("selftest {name} fail {reason}");
        false
    }
}

async fn run_refresh(client: &Client, stored: Option<Session>) -> bool {
    let Some(mut session) = stored else {
        println!("selftest refresh fail no stored session");
        return false;
    };
    // refresh_cookie_if_needed persists the new session before confirm/refresh.
    if let Err(e) = client.refresh_cookie_if_needed(&mut session, true).await {
        println!("selftest refresh fail {e}");
        return false;
    }
    match client.nav().await {
        Ok(nav) if nav.is_login => {
            println!("selftest refresh ok");
            true
        }
        Ok(_) => {
            println!("selftest refresh fail not logged in after refresh");
            false
        }
        Err(e) => {
            println!("selftest refresh fail {e}");
            false
        }
    }
}
