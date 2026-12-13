// On-screen button prompts (PC keyboard key caps, PlayStation, or stock Xbox):
//   MORFIN_PROMPTS env var overrides; otherwise `Prompts` in `bindings.ini`
//   (`auto` selects PC keyboard key caps whenever `bindings.ini` is active).
pub(super) fn install(image: &morfin_loader::LoadedImage, hash: &str) {
    use morfin_game::prompts::Style;
    use morfin_hle::modules::gameinput::mnk::{self, PromptMode};
    let env_style = std::env::var("MORFIN_PROMPTS")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase());
    enum SelectedPrompts {
        Auto,
        Fixed(Style),
        Off,
    }
    let selected = match env_style.as_deref() {
        Some("0" | "off" | "xbox" | "none") => SelectedPrompts::Off,
        Some("playstation" | "ps" | "dualsense") => SelectedPrompts::Fixed(Style::PlayStation),
        Some("keys" | "keycaps" | "keyboard" | "kb") => SelectedPrompts::Fixed(Style::KeyCaps),
        Some("auto") => SelectedPrompts::Auto,
        _ => match mnk::prompt_mode() {
            PromptMode::Auto => SelectedPrompts::Auto,
            PromptMode::Keys => SelectedPrompts::Fixed(Style::KeyCaps),
            PromptMode::PlayStation => SelectedPrompts::Fixed(Style::PlayStation),
            PromptMode::Xbox => SelectedPrompts::Off,
        },
    };
    if mnk::enabled() {
        morfin_game::prompts::use_bound_keys(mnk::bound_keys());
    }
    if let Some(b) = morfin_game::identify(hash) {
        match selected {
            SelectedPrompts::Auto => {
                let at_start = if morfin_hle::modules::gameinput::playstation::connected() {
                    Some(Style::PlayStation)
                } else if morfin_hle::modules::gameinput::xinput_connected() {
                    None
                } else if mnk::enabled() {
                    Some(Style::KeyCaps)
                } else {
                    None
                };
                let pick: morfin_game::prompts::hook::Pick = Box::new(move || {
                    use morfin_hle::modules::gameinput::LastInput;
                    match morfin_hle::modules::gameinput::last_input() {
                        None => at_start,
                        Some(LastInput::KeyboardMouse) => Some(Style::KeyCaps),
                        Some(LastInput::PlayStationPad) => Some(Style::PlayStation),
                        Some(LastInput::Pad) => None,
                    }
                });
                // SAFETY: image is mapped and no title threads run yet.
                match unsafe {
                    morfin_game::prompts::hook::install(
                        image,
                        b.key_prompts,
                        vec![Style::KeyCaps, Style::PlayStation],
                        pick,
                    )
                } {
                    Ok(()) => {
                        println!("prompts        live auto (KBM / PlayStation / Xbox): hook placed")
                    }
                    Err(refused) => println!("prompts        live auto: {refused}"),
                }
            }
            SelectedPrompts::Fixed(style) => {
                let label = match style {
                    Style::PlayStation => "PlayStation symbols",
                    Style::KeyCaps => "Keyboard key caps",
                };
                let pick: morfin_game::prompts::hook::Pick = Box::new(move || Some(style));
                // SAFETY: image is mapped and no title threads run yet.
                match unsafe {
                    morfin_game::prompts::hook::install(image, b.key_prompts, vec![style], pick)
                } {
                    Ok(()) => println!("prompts        {label}: hook placed"),
                    Err(refused) => println!("prompts        {label}: {refused}"),
                }
            }
            SelectedPrompts::Off => {}
        }
    }
}
