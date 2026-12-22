//! X keysyms for the keys Computer Use can press. The X11 and Wayland drivers
//! both take keysyms, so a chord means the same thing on either.

/// A chord: the modifiers to hold, and the keys to press while they are down.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Chord {
    pub modifiers: Vec<u32>,
    pub keys: Vec<u32>,
}

/// Read a whole chord before anything is pressed, so an unknown key cannot
/// leave half of it typed.
pub(crate) fn chord(keys: &[String]) -> Result<Chord, String> {
    let mut chord = Chord {
        modifiers: Vec::new(),
        keys: Vec::new(),
    };
    for key in keys {
        if let Some(modifier) = modifier(key) {
            chord.modifiers.push(modifier);
        } else {
            chord.keys.push(named(key)?);
        }
    }
    // A modifier on its own is a tap of that key.
    if chord.keys.is_empty() {
        chord.keys.extend(chord.modifiers.pop());
    }
    if chord.keys.is_empty() {
        return Err("Keypress requires at least one key.".into());
    }
    Ok(chord)
}

fn modifier(key: &str) -> Option<u32> {
    Some(match key.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => 0xffe3,
        "shift" => 0xffe1,
        "alt" | "option" => 0xffe9,
        "cmd" | "command" | "meta" | "super" | "win" => 0xffeb,
        _ => return None,
    })
}

fn named(key: &str) -> Result<u32, String> {
    // A space is a key of its own, so only names are trimmed.
    let mut characters = key.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        // "Ctrl+L" names the L key; Shift is asked for by name.
        return Ok(character_keysym(character.to_ascii_lowercase()));
    }
    let name = key.trim().to_ascii_lowercase();
    Ok(match name.as_str() {
        "escape" | "esc" => 0xff1b,
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "space" | "spacebar" => 0x20,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" | "ins" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" | "page_up" | "pgup" => 0xff55,
        "pagedown" | "page_down" | "pgdn" => 0xff56,
        "arrowup" | "up" => 0xff52,
        "arrowdown" | "down" => 0xff54,
        "arrowleft" | "left" => 0xff51,
        "arrowright" | "right" => 0xff53,
        function => match function.strip_prefix('f').and_then(|n| n.parse().ok()) {
            Some(number @ 1..=12) => 0xffbd + number,
            _ => return Err(format!("unsupported key: {key}")),
        },
    })
}

/// The keysym that types `character`.
pub(crate) fn character_keysym(character: char) -> u32 {
    match character {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        // Latin-1 keysyms are the code points themselves.
        ' '..='~' | '\u{a0}'..='\u{ff}' => character as u32,
        _ => 0x0100_0000 | character as u32,
    }
}

/// Wheel clicks for a scroll given in browser pixels.
pub(crate) fn wheel_clicks(pixels: f64) -> i32 {
    /// What browsers report for one click of a mouse wheel.
    const PIXELS_PER_CLICK: f64 = 120.0;
    if pixels == 0.0 || !pixels.is_finite() {
        return 0;
    }
    let clicks = (pixels.abs() / PIXELS_PER_CLICK).round().clamp(1.0, 1000.0);
    clicks.copysign(pixels) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(keys: &[&str]) -> Result<Chord, String> {
        chord(&keys.iter().map(|&key| key.to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn chords_hold_their_modifiers() {
        let copy = keys(&["CTRL", "Shift", "C"]).unwrap();
        assert_eq!(copy.modifiers, [0xffe3, 0xffe1]);
        assert_eq!(copy.keys, [u32::from('c')]);
        assert_eq!(keys(&["Meta"]).unwrap().keys, [0xffeb]);
        assert_eq!(keys(&["Escape"]).unwrap().keys, [0xff1b]);
        assert_eq!(keys(&["F12"]).unwrap().keys, [0xffc9]);
        assert_eq!(keys(&[" "]).unwrap().keys, [0x20]);
        for unknown in [&["Ctrl", "Nope"][..], &["F13"], &[""], &[]] {
            assert!(keys(unknown).is_err(), "{unknown:?}");
        }
    }

    #[test]
    fn characters_map_to_the_keysym_that_types_them() {
        assert_eq!(character_keysym('A'), 0x41);
        assert_eq!(character_keysym('é'), 0xe9);
        assert_eq!(character_keysym('\n'), 0xff0d);
        assert_eq!(character_keysym('€'), 0x0100_20ac);
    }

    #[test]
    fn scroll_pixels_become_wheel_clicks() {
        assert_eq!(wheel_clicks(400.0), 3);
        assert_eq!(wheel_clicks(-600.0), -5);
        assert_eq!(wheel_clicks(5.0), 1);
        assert_eq!(wheel_clicks(0.0), 0);
        assert_eq!(wheel_clicks(f64::NAN), 0);
    }
}
