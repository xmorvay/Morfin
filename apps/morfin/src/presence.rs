use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use discord_rich_presence::{DiscordIpc, DiscordIpcClient, activity};

pub(crate) struct Presence {
    stop: Sender<()>,
    finished: Receiver<()>,
}

impl Drop for Presence {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        let _ = self.finished.recv_timeout(Duration::from_millis(150));
    }
}

fn discord_option(key: &str) -> Result<String, std::env::VarError> {
    std::env::var(format!("MORFIN_DISCORD_{key}"))
}

pub(crate) fn start(started: SystemTime) -> Option<Presence> {
    let id = discord_option("APP_ID").ok()?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    if !is_application_id(id) {
        tracing::warn!("discord presence: invalid MORFIN_DISCORD_APP_ID");
        return None;
    }
    let id = id.to_owned();
    let started = started.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let details = discord_option("DETAILS").unwrap_or_default();
    let custom = details.trim().to_owned();
    let mut card = activity::Activity::new()
        .name("Grand Theft Auto VI")
        .timestamps(activity::Timestamps::new().start(started));
    let asset = discord_option("ASSET").unwrap_or_default();
    if let Some(image) = game_artwork(&id, &asset) {
        card = card.assets(
            activity::Assets::new()
                .large_image(image.to_owned())
                .large_text("Grand Theft Auto VI"),
        );
    }

    let (stop, stopping) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("morfin-discord".to_owned())
        .spawn(move || {
            let _done = done;
            while stopping.try_recv() == Err(TryRecvError::Empty) {
                let mut client = DiscordIpcClient::new(&id);
                if client.connect().is_ok() {
                    let mut last = None;
                    loop {
                        let current = morfin_hle::mouselook::activity_details();
                        let details = display_details(&custom, current);
                        if last != Some(details) {
                            let update = card.clone().details(details.to_owned());
                            let Ok((_, reply)) =
                                client.set_activity(update).and_then(|()| client.recv())
                            else {
                                break;
                            };
                            if reply["evt"].as_str() == Some("ERROR")
                                || reply["cmd"].as_str() != Some("SET_ACTIVITY")
                            {
                                tracing::debug!("discord presence: activity not confirmed");
                                break;
                            }
                            tracing::info!(
                                artwork = reply["data"]["assets"]["large_image"].is_string(),
                                status = details,
                                "discord presence: activity accepted"
                            );
                            last = Some(details);
                        }
                        // Refresh periodically to detect a restarted Discord client.
                        let mut stop = false;
                        for tick in 1..=30 {
                            if stopping.recv_timeout(Duration::from_secs(1))
                                != Err(RecvTimeoutError::Timeout)
                            {
                                stop = true;
                                break;
                            }
                            if tick >= 5
                                && display_details(
                                    &custom,
                                    morfin_hle::mouselook::activity_details(),
                                ) != details
                            {
                                break;
                            }
                            if tick == 30 {
                                last = None;
                            }
                        }
                        if stop {
                            let _ = client.clear_activity();
                            return;
                        }
                    }
                }
                drop(client);
                if stopping.recv_timeout(Duration::from_secs(5)) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
            }
        })
        .ok()?;
    Some(Presence { stop, finished })
}

fn display_details<'a>(custom: &'a str, current: &'a str) -> &'a str {
    match custom {
        "" | "Morfin" | "Playing on PC" | "In Leonida" | "Entering Leonida" => current,
        _ => custom,
    }
}

#[test]
fn presence_details() {
    assert_eq!(display_details("Playing on PC", "Paused"), "Paused");
    for legacy in ["", "Morfin", "In Leonida", "Entering Leonida"] {
        for state in ["Loading", "Main Menu", "Story Mode", "Paused"] {
            assert_eq!(display_details(legacy, state), state);
        }
    }
    assert_eq!(display_details("Custom", "Paused"), "Custom");
}

fn is_application_id(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit()) && value.parse::<u64>().is_ok_and(|id| id != 0)
}

fn game_artwork<'a>(id: &str, value: &'a str) -> Option<&'a str> {
    // Older launcher profiles also supplied the menu icon to the game.
    image_asset(value)
        .filter(|url| {
            let path = url.split(['?', '#']).next().unwrap_or_default();
            !path.to_ascii_lowercase().ends_with("/launcher/native/f/morfin.png")
                && !(id == "1542936209540784188" && path.eq_ignore_ascii_case("morfin"))
        })
        .or_else(|| (id == "1542936209540784188").then_some(
            "https://cdn.discordapp.com/app-icons/1542936209540784188/4db5da1d537539a1dc24f786036753ad.png?size=512"
        ))
}

fn image_asset(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return None;
    }
    if value.starts_with("https://")
        || value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Some(value)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{game_artwork, image_asset, is_application_id};

    #[test]
    fn game_replaces_legacy_launcher_artwork_but_keeps_custom_assets() {
        let id = "1542936209540784188";
        let old =
            "https://raw.githubusercontent.com/xmorvay/Morfin/main/launcher/native/f/Morfin.png";
        let default = game_artwork(id, "").unwrap();
        assert!(default.contains("/app-icons/1542936209540784188/"));
        assert_eq!(game_artwork(id, old), Some(default));
        assert_eq!(game_artwork(id, &format!("{old}?v=1")), Some(default));
        assert_eq!(game_artwork(id, "morfin"), Some(default));
        assert_eq!(game_artwork("123", "morfin"), Some("morfin"));
        assert_eq!(game_artwork(id, "custom"), Some("custom"));
        assert_eq!(game_artwork("123", ""), None);
    }

    #[test]
    fn application_id_requires_nonzero_decimal() {
        assert!(is_application_id("123456789012345678"));
        for malformed in ["", "0", "+1", "-1", "app", "1 2", "18446744073709551616"] {
            assert!(!is_application_id(malformed), "{malformed:?}");
        }
    }

    #[test]
    fn accepts_asset_keys_and_case_sensitive_public_image_urls() {
        assert_eq!(image_asset(" cover_art "), Some("cover_art"));
        assert_eq!(
            image_asset("https://example.com/Artwork.png"),
            Some("https://example.com/Artwork.png")
        );
        for malformed in [
            "",
            "two words",
            "http://example.com/art.png",
            "file:///logo.png",
        ] {
            assert_eq!(image_asset(malformed), None);
        }
    }
}
