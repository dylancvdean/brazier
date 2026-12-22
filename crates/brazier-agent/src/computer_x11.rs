//! Direct X11 capture and XTEST input. No xdotool or ImageMagick process.

use std::time::Duration;

use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat,
            KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

use crate::computer_keys::{Chord, character_keysym, wheel_clicks};

fn connection() -> Result<(RustConnection, usize), String> {
    RustConnection::connect(None).map_err(|e| format!("connect to X11: {e}"))
}
fn root(connection: &RustConnection, screen: usize) -> Result<(u32, u16, u16), String> {
    let screen = connection
        .setup()
        .roots
        .get(screen)
        .ok_or("X11 screen is unavailable")?;
    Ok((screen.root, screen.width_in_pixels, screen.height_in_pixels))
}
fn coordinate(value: f64) -> i16 {
    value.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16
}

pub fn screenshot() -> Result<Vec<u8>, String> {
    let (connection, screen) = connection()?;
    let (root, width, height) = root(&connection, screen)?;
    let image = connection
        .get_image(ImageFormat::Z_PIXMAP, root, 0, 0, width, height, u32::MAX)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    let pixels = usize::from(width) * usize::from(height);
    let stride = image.data.len() / pixels;
    if !matches!(stride, 3 | 4) {
        return Err(format!("unsupported X11 pixel stride {stride}"));
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for pixel in image.data.chunks_exact(stride) {
        rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, u32::from(width), u32::from(height));
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .map_err(|e| e.to_string())?
        .write_image_data(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(png)
}

fn motion(connection: &RustConnection, root: u32, x: f64, y: f64) -> Result<(), String> {
    connection
        .xtest_fake_input(
            MOTION_NOTIFY_EVENT,
            0,
            0,
            root,
            coordinate(x),
            coordinate(y),
            0,
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
    connection.flush().map_err(|e| e.to_string())
}
fn button(connection: &RustConnection, root: u32, button: u8, pressed: bool) -> Result<(), String> {
    connection
        .xtest_fake_input(
            if pressed {
                BUTTON_PRESS_EVENT
            } else {
                BUTTON_RELEASE_EVENT
            },
            button,
            0,
            root,
            0,
            0,
            0,
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
    connection.flush().map_err(|e| e.to_string())
}
pub fn click(x: f64, y: f64, button_number: u8, count: usize) -> Result<(), String> {
    let (connection, screen) = connection()?;
    let (root, _, _) = root(&connection, screen)?;
    motion(&connection, root, x, y)?;
    for _ in 0..count {
        button(&connection, root, button_number, true)?;
        button(&connection, root, button_number, false)?;
    }
    Ok(())
}
pub fn move_to(x: f64, y: f64) -> Result<(), String> {
    let (c, s) = connection()?;
    let (r, _, _) = root(&c, s)?;
    motion(&c, r, x, y)
}
pub fn drag(start_x: f64, start_y: f64, end_x: f64, end_y: f64) -> Result<(), String> {
    let (c, s) = connection()?;
    let (r, _, _) = root(&c, s)?;
    motion(&c, r, start_x, start_y)?;
    button(&c, r, 1, true)?;
    motion(&c, r, end_x, end_y)?;
    button(&c, r, 1, false)
}
/// Turn the wheel over a point. X11 has no pixel scrolling: each click is a
/// press of button 4 to 7.
pub fn scroll(x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
    let (c, s) = connection()?;
    let (r, _, _) = root(&c, s)?;
    motion(&c, r, x, y)?;
    for (clicks, back, forward) in [(wheel_clicks(delta_y), 4, 5), (wheel_clicks(delta_x), 6, 7)] {
        let button_number = if clicks < 0 { back } else { forward };
        for _ in 0..clicks.unsigned_abs() {
            button(&c, r, button_number, true)?;
            button(&c, r, button_number, false)?;
        }
    }
    Ok(())
}

const SHIFT: u32 = 0xffe1;
/// Time for applications to read a changed keyboard map.
const REMAP_DELAY: Duration = Duration::from_millis(60);

struct Keyboard {
    connection: RustConnection,
    root: u32,
    first: u8,
    /// Keysyms per keycode in `keysyms`.
    width: u8,
    keysyms: Vec<u32>,
}

impl Keyboard {
    fn open() -> Result<Self, String> {
        let (connection, screen) = connection()?;
        let (root, _, _) = root(&connection, screen)?;
        let setup = connection.setup();
        let first = setup.min_keycode;
        let count = setup.max_keycode - first + 1;
        let mapping = connection
            .get_keyboard_mapping(first, count)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            connection,
            root,
            first,
            width: mapping.keysyms_per_keycode,
            keysyms: mapping.keysyms,
        })
    }

    fn keycodes(&self) -> impl Iterator<Item = (u8, &[u32])> {
        (self.first..=u8::MAX).zip(self.keysyms.chunks(usize::from(self.width).max(1)))
    }

    /// The key that gives `keysym`, and whether Shift must be held for it.
    fn find(&self, keysym: u32) -> Option<(u8, bool)> {
        [false, true].into_iter().find_map(|shifted| {
            self.keycodes()
                .find(|(_, symbols)| symbols.get(usize::from(shifted)) == Some(&keysym))
                .map(|(code, _)| (code, shifted))
        })
    }

    /// Keys the layout gives no meaning to.
    fn spare_keycodes(&self) -> Vec<u8> {
        self.keycodes()
            .filter(|(_, symbols)| symbols.iter().all(|symbol| *symbol == 0))
            .map(|(code, _)| code)
            .collect()
    }

    fn remap(&self, code: u8, keysym: u32) -> Result<(), String> {
        self.connection
            .change_keyboard_mapping(1, code, self.width, &vec![keysym; usize::from(self.width)])
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())
    }

    fn send(&self, code: u8, pressed: bool) -> Result<(), String> {
        let kind = if pressed {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        };
        self.connection
            .xtest_fake_input(kind, code, 0, self.root, 0, 0, 0)
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())
    }

    fn tap(&self, code: u8, shifted: bool) -> Result<(), String> {
        let shift = if shifted {
            Some(self.find(SHIFT).ok_or("X11 layout has no Shift key")?.0)
        } else {
            None
        };
        self.hold(shift.as_slice(), || {
            self.send(code, true)?;
            self.send(code, false)
        })
    }

    /// Run `body` with `codes` held. They are let go even when it fails, since
    /// a stuck modifier would break the person's own typing.
    fn hold(&self, codes: &[u8], body: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        let mut result = Ok(());
        let mut held = 0;
        for code in codes {
            result = self.send(*code, true);
            if result.is_err() {
                break;
            }
            held += 1;
        }
        if result.is_ok() {
            result = body();
        }
        for code in codes[..held].iter().rev() {
            result = result.and(self.send(*code, false));
        }
        result
    }
}

pub(crate) fn press(chord: &Chord) -> Result<(), String> {
    let keyboard = Keyboard::open()?;
    let find = |keysym: &u32| {
        keyboard
            .find(*keysym)
            .ok_or_else(|| format!("X11 layout has no key for keysym {keysym:#x}"))
    };
    let modifiers: Vec<u8> = chord
        .modifiers
        .iter()
        .map(|modifier| find(modifier).map(|(code, _)| code))
        .collect::<Result<_, _>>()?;
    let keys: Vec<(u8, bool)> = chord.keys.iter().map(find).collect::<Result<_, _>>()?;
    let shift_held = chord.modifiers.contains(&SHIFT);
    keyboard.hold(&modifiers, || {
        keys.iter()
            .try_for_each(|(code, shifted)| keyboard.tap(*code, *shifted && !shift_held))
    })
}

/// Type text. A character the layout cannot give is put on an unused key for
/// as long as it takes to type it.
pub fn type_text(text: &str) -> Result<(), String> {
    let keyboard = Keyboard::open()?;
    let spare = keyboard.spare_keycodes();
    let mut rest: &[u32] = &text.chars().map(character_keysym).collect::<Vec<_>>();
    while !rest.is_empty() {
        let mut borrowed: Vec<u32> = Vec::new();
        let mut count = 0;
        for keysym in rest {
            if keyboard.find(*keysym).is_none() && !borrowed.contains(keysym) {
                if borrowed.len() == spare.len() {
                    break;
                }
                borrowed.push(*keysym);
            }
            count += 1;
        }
        if count == 0 {
            return Err(format!(
                "X11 layout has no key for keysym {:#x}, and no unused key to put it on",
                rest[0]
            ));
        }
        let (part, after) = rest.split_at(count);
        rest = after;
        let typed = borrowed
            .iter()
            .zip(&spare)
            .try_for_each(|(keysym, code)| keyboard.remap(*code, *keysym))
            .and_then(|()| {
                if !borrowed.is_empty() {
                    std::thread::sleep(REMAP_DELAY);
                }
                part.iter().try_for_each(|keysym| {
                    let borrowed = borrowed.iter().position(|other| other == keysym);
                    let (code, shifted) = borrowed
                        .map(|index| (spare[index], false))
                        .or_else(|| keyboard.find(*keysym))
                        .ok_or("the X11 keyboard map changed while typing")?;
                    keyboard.tap(code, shifted)
                })
            });
        if !borrowed.is_empty() {
            // Applications look a key up when they handle it, not when it is sent.
            std::thread::sleep(REMAP_DELAY);
        }
        let restored = spare[..borrowed.len()]
            .iter()
            .try_for_each(|code| keyboard.remap(*code, 0));
        typed.and(restored)?;
    }
    Ok(())
}
