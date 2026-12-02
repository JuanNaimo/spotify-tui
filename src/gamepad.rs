use crossterm::event::KeyCode;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

const MUOS_INPUT: &str = "/opt/muos/device/config/input";
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const EVENT_SIZE: usize = 2 * std::mem::size_of::<usize>() + 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PadEvent {
    Press(KeyCode),
    Release(KeyCode),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mapping {
    buttons: Vec<(u16, KeyCode)>,
    hat_x: u16,
    hat_y: u16,
}

impl Mapping {
    pub fn load(base: &Path) -> Self {
        let code = |rel: &str, default: u16| {
            std::fs::read_to_string(base.join("code").join(rel))
                .ok()
                .and_then(|s| s.trim().parse::<u16>().ok())
                .filter(|c| *c > 0)
                .unwrap_or(default)
        };
        let buttons = vec![
            (code("button/a", 304), KeyCode::Enter),
            (code("button/b", 305), KeyCode::Esc),
            (code("button/x", 307), KeyCode::Char(' ')),
            (code("button/y", 306), KeyCode::Char('s')),
            (code("button/l1", 308), KeyCode::Char('p')),
            (code("button/r1", 309), KeyCode::Char('n')),
            (code("button/l2", 314), KeyCode::Char('-')),
            (code("button/r2", 315), KeyCode::Char('=')),
            (code("button/select", 310), KeyCode::Tab),
            (code("button/start", 311), KeyCode::Char('q')),
        ];
        Self { buttons, hat_x: code("dpad/left", 16), hat_y: code("dpad/up", 17) }
    }
}

#[derive(Default)]
pub struct Decoder {
    x: i32,
    y: i32,
}

impl Decoder {
    pub fn decode(&mut self, map: &Mapping, ev_type: u16, code: u16, value: i32) -> Vec<PadEvent> {
        match ev_type {
            EV_KEY => match map.buttons.iter().find(|(c, _)| *c == code) {
                Some((_, key)) if value == 1 => vec![PadEvent::Press(*key)],
                Some((_, key)) if value == 0 => vec![PadEvent::Release(*key)],
                _ => Vec::new(),
            },
            EV_ABS if code == map.hat_x => {
                let out = axis(self.x, value.signum(), KeyCode::Left, KeyCode::Right);
                self.x = value.signum();
                out
            }
            EV_ABS if code == map.hat_y => {
                let out = axis(self.y, value.signum(), KeyCode::Up, KeyCode::Down);
                self.y = value.signum();
                out
            }
            _ => Vec::new(),
        }
    }
}

fn axis(old: i32, value: i32, neg: KeyCode, pos: KeyCode) -> Vec<PadEvent> {
    let key = |v: i32| if v < 0 { neg } else { pos };
    let mut out = Vec::new();
    if old != 0 && old != value {
        out.push(PadEvent::Release(key(old)));
    }
    if value != 0 && old != value {
        out.push(PadEvent::Press(key(value)));
    }
    out
}

pub fn device_path() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("SPOTY_GAMEPAD") {
        let v = v.trim();
        return if v.is_empty() || v == "0" { None } else { Some(PathBuf::from(v)) };
    }
    let general = std::fs::read_to_string(Path::new(MUOS_INPUT).join("general")).ok()?;
    let path = PathBuf::from(general.trim());
    path.exists().then_some(path)
}

pub fn spawn(path: PathBuf, tx: Sender<PadEvent>) {
    let map = Mapping::load(Path::new(MUOS_INPUT));
    std::thread::spawn(move || {
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                log::error!("joystick {}: {}", path.display(), e);
                return;
            }
        };
        log::info!("joystick: leyendo {}", path.display());
        let mut decoder = Decoder::default();
        let mut buf = [0u8; EVENT_SIZE];
        let off = EVENT_SIZE - 8;
        while file.read_exact(&mut buf).is_ok() {
            let ev_type = u16::from_ne_bytes([buf[off], buf[off + 1]]);
            let code = u16::from_ne_bytes([buf[off + 2], buf[off + 3]]);
            let value = i32::from_ne_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
            for ev in decoder.decode(&map, ev_type, code, value) {
                if tx.send(ev).is_err() {
                    return;
                }
            }
        }
        log::warn!("joystick: se cerró {}", path.display());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_buttons_and_dpad_with_releases() {
        let map = Mapping::load(Path::new("/nonexistent"));
        let mut d = Decoder::default();
        assert_eq!(d.decode(&map, EV_KEY, 304, 1), vec![PadEvent::Press(KeyCode::Enter)]);
        assert_eq!(d.decode(&map, EV_KEY, 304, 2), vec![]);
        assert_eq!(d.decode(&map, EV_KEY, 304, 0), vec![PadEvent::Release(KeyCode::Enter)]);
        assert_eq!(d.decode(&map, EV_ABS, 17, -1), vec![PadEvent::Press(KeyCode::Up)]);
        assert_eq!(
            d.decode(&map, EV_ABS, 17, 1),
            vec![PadEvent::Release(KeyCode::Up), PadEvent::Press(KeyCode::Down)]
        );
        assert_eq!(d.decode(&map, EV_ABS, 17, 0), vec![PadEvent::Release(KeyCode::Down)]);
        assert_eq!(d.decode(&map, EV_ABS, 16, 1), vec![PadEvent::Press(KeyCode::Right)]);
        assert_eq!(d.decode(&map, 0, 0, 0), vec![]);
    }
}
