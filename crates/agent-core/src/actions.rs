//! `POST /api/input` 의 [`Action`] 목록 → input 이벤트·대기 순서열.
//!
//! 좌표 = 화면 원본 픽셀. `scale` 을 주면 그 배율 스크린샷 기준 좌표로 보고 `÷ scale` 한다.
//! 정규화 = 원본 픽셀 ÷ (width, height), 0~1 로 자름.

use taildesk_proto::keys::{code_for, parse_combo, Combo};
use taildesk_proto::{Action, InputEvent, WHEEL_NOTCH};

/// 실행 단계
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Ev(InputEvent),
    Sleep(u64),
}

/// 대상 화면 크기와 좌표 배율
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

pub const CLICK_HOLD_MS: u64 = 30;
pub const DOUBLE_CLICK_GAP_MS: u64 = 80;
pub const DRAG_STEPS: u32 = 10;
pub const DRAG_STEP_MS: u64 = 15;
pub const KEY_HOLD_MS: u64 = 20;
pub const MAX_WAIT_MS: u64 = 10_000;
pub const MAX_ACTIONS: usize = 500;

impl Geometry {
    fn norm(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("좌표가 숫자가 아닙니다".into());
        }
        let s = if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 };
        let w = self.width.max(1) as f64;
        let h = self.height.max(1) as f64;
        Ok(((x / s / w).clamp(0.0, 1.0), (y / s / h).clamp(0.0, 1.0)))
    }

    fn mm(&self, x: f64, y: f64) -> Result<Step, String> {
        let (nx, ny) = self.norm(x, y)?;
        Ok(Step::Ev(InputEvent::MouseMove { x: nx, y: ny }))
    }
}

fn opt_move(g: &Geometry, x: Option<f64>, y: Option<f64>, out: &mut Vec<Step>) -> Result<(), String> {
    match (x, y) {
        (Some(x), Some(y)) => {
            out.push(g.mm(x, y)?);
            Ok(())
        }
        (None, None) => Ok(()),
        _ => Err("x 와 y 는 함께 주어야 합니다".into()),
    }
}

fn key_code(name: &str) -> Result<&'static str, String> {
    code_for(name).ok_or_else(|| format!("알 수 없는 키: {name}"))
}

/// 동작 목록 → 단계. 하나라도 잘못되면 아무것도 실행하지 않도록 먼저 전부 검사한다.
pub fn plan(actions: &[Action], g: Geometry) -> Result<Vec<Step>, String> {
    if actions.len() > MAX_ACTIONS {
        return Err(format!("동작이 너무 많습니다 (최대 {MAX_ACTIONS}개)"));
    }
    let mut out = Vec::new();
    for (i, a) in actions.iter().enumerate() {
        plan_one(a, &g, &mut out).map_err(|e| format!("동작 {}번: {e}", i + 1))?;
    }
    Ok(out)
}

fn plan_one(a: &Action, g: &Geometry, out: &mut Vec<Step>) -> Result<(), String> {
    match a {
        Action::Move { x, y } => out.push(g.mm(*x, *y)?),
        Action::Click { x, y, button, count } => {
            opt_move(g, *x, *y, out)?;
            let b = button.code();
            let n = (*count).clamp(1, 10);
            for i in 0..n {
                out.push(Step::Ev(InputEvent::MouseDown { b }));
                out.push(Step::Sleep(CLICK_HOLD_MS));
                out.push(Step::Ev(InputEvent::MouseUp { b }));
                if i + 1 < n {
                    out.push(Step::Sleep(DOUBLE_CLICK_GAP_MS));
                }
            }
        }
        Action::Down { x, y, button } => {
            opt_move(g, *x, *y, out)?;
            out.push(Step::Ev(InputEvent::MouseDown { b: button.code() }));
        }
        Action::Up { x, y, button } => {
            opt_move(g, *x, *y, out)?;
            out.push(Step::Ev(InputEvent::MouseUp { b: button.code() }));
        }
        Action::Scroll { x, y, dx, dy } => {
            opt_move(g, *x, *y, out)?;
            if !dx.is_finite() || !dy.is_finite() {
                return Err("스크롤 양이 숫자가 아닙니다".into());
            }
            out.push(Step::Ev(InputEvent::Wheel { dx: dx * WHEEL_NOTCH, dy: dy * WHEEL_NOTCH }));
        }
        Action::Drag { from_x, from_y, to_x, to_y, button } => {
            let b = button.code();
            out.push(g.mm(*from_x, *from_y)?);
            out.push(Step::Sleep(DRAG_STEP_MS));
            out.push(Step::Ev(InputEvent::MouseDown { b }));
            for i in 1..=DRAG_STEPS {
                let t = i as f64 / DRAG_STEPS as f64;
                out.push(Step::Sleep(DRAG_STEP_MS));
                out.push(g.mm(from_x + (to_x - from_x) * t, from_y + (to_y - from_y) * t)?);
            }
            out.push(Step::Sleep(DRAG_STEP_MS));
            out.push(Step::Ev(InputEvent::MouseUp { b }));
        }
        Action::Type { text } => {
            if !text.is_empty() {
                out.push(Step::Ev(InputEvent::Text { s: text.clone() }));
            }
        }
        Action::Key { combo } => match parse_combo(combo)? {
            Combo::Sas => out.push(Step::Ev(InputEvent::Sas)),
            Combo::Keys(codes) => {
                for c in &codes {
                    out.push(Step::Ev(InputEvent::KeyDown { c: c.to_string() }));
                }
                out.push(Step::Sleep(KEY_HOLD_MS));
                for c in codes.iter().rev() {
                    out.push(Step::Ev(InputEvent::KeyUp { c: c.to_string() }));
                }
            }
        },
        Action::KeyDown { key } => out.push(Step::Ev(InputEvent::KeyDown { c: key_code(key)?.to_string() })),
        Action::KeyUp { key } => out.push(Step::Ev(InputEvent::KeyUp { c: key_code(key)?.to_string() })),
        Action::Wait { ms } => out.push(Step::Sleep((*ms).min(MAX_WAIT_MS))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_proto::MouseButton;

    const G: Geometry = Geometry { width: 1000, height: 500, scale: 1.0 };

    fn evs(steps: &[Step]) -> Vec<InputEvent> {
        steps.iter().filter_map(|s| if let Step::Ev(e) = s { Some(e.clone()) } else { None }).collect()
    }

    #[test]
    fn click_and_double_click() {
        let s = plan(&[Action::Click { x: Some(500.0), y: Some(250.0), button: MouseButton::Left, count: 1 }], G).unwrap();
        assert_eq!(
            s,
            vec![
                Step::Ev(InputEvent::MouseMove { x: 0.5, y: 0.5 }),
                Step::Ev(InputEvent::MouseDown { b: 0 }),
                Step::Sleep(30),
                Step::Ev(InputEvent::MouseUp { b: 0 }),
            ]
        );
        let s = plan(&[Action::Click { x: None, y: None, button: MouseButton::Right, count: 2 }], G).unwrap();
        assert_eq!(
            s,
            vec![
                Step::Ev(InputEvent::MouseDown { b: 2 }),
                Step::Sleep(30),
                Step::Ev(InputEvent::MouseUp { b: 2 }),
                Step::Sleep(80),
                Step::Ev(InputEvent::MouseDown { b: 2 }),
                Step::Sleep(30),
                Step::Ev(InputEvent::MouseUp { b: 2 }),
            ]
        );
    }

    #[test]
    fn scale_and_clamp() {
        let g = Geometry { width: 1000, height: 500, scale: 0.5 };
        let s = plan(&[Action::Move { x: 250.0, y: 125.0 }, Action::Move { x: 9999.0, y: -5.0 }], g).unwrap();
        assert_eq!(evs(&s), vec![InputEvent::MouseMove { x: 0.5, y: 0.5 }, InputEvent::MouseMove { x: 1.0, y: 0.0 }]);
    }

    #[test]
    fn drag_steps() {
        let s = plan(&[Action::Drag { from_x: 0.0, from_y: 0.0, to_x: 1000.0, to_y: 500.0, button: MouseButton::Left }], G).unwrap();
        let e = evs(&s);
        assert_eq!(e.first(), Some(&InputEvent::MouseMove { x: 0.0, y: 0.0 }));
        assert_eq!(e[1], InputEvent::MouseDown { b: 0 });
        assert_eq!(e.iter().filter(|e| matches!(e, InputEvent::MouseMove { .. })).count(), 1 + DRAG_STEPS as usize);
        assert_eq!(e[e.len() - 2], InputEvent::MouseMove { x: 1.0, y: 1.0 });
        assert_eq!(e.last(), Some(&InputEvent::MouseUp { b: 0 }));
        assert_eq!(s.iter().filter(|s| **s == Step::Sleep(DRAG_STEP_MS)).count(), DRAG_STEPS as usize + 2);
    }

    #[test]
    fn keys() {
        let s = plan(&[Action::Key { combo: "ctrl+shift+esc".into() }], G).unwrap();
        assert_eq!(
            evs(&s),
            vec![
                InputEvent::KeyDown { c: "ControlLeft".into() },
                InputEvent::KeyDown { c: "ShiftLeft".into() },
                InputEvent::KeyDown { c: "Escape".into() },
                InputEvent::KeyUp { c: "Escape".into() },
                InputEvent::KeyUp { c: "ShiftLeft".into() },
                InputEvent::KeyUp { c: "ControlLeft".into() },
            ]
        );
        assert_eq!(plan(&[Action::Key { combo: "ctrl+alt+del".into() }], G).unwrap(), vec![Step::Ev(InputEvent::Sas)]);
        assert_eq!(evs(&plan(&[Action::KeyDown { key: "shift".into() }], G).unwrap()), vec![InputEvent::KeyDown { c: "ShiftLeft".into() }]);
        let e = plan(&[Action::Type { text: "a".into() }, Action::Key { combo: "ctrl+nope".into() }], G).unwrap_err();
        assert!(e.contains("2번") && e.contains("nope"), "{e}");
    }

    #[test]
    fn scroll_wait_type() {
        let s = plan(
            &[
                Action::Scroll { x: Some(100.0), y: Some(50.0), dx: 0.0, dy: -3.0 },
                Action::Wait { ms: 99_999 },
                Action::Type { text: "안녕".into() },
            ],
            G,
        )
        .unwrap();
        assert_eq!(
            s,
            vec![
                Step::Ev(InputEvent::MouseMove { x: 0.1, y: 0.1 }),
                Step::Ev(InputEvent::Wheel { dx: 0.0, dy: -360.0 }),
                Step::Sleep(MAX_WAIT_MS),
                Step::Ev(InputEvent::Text { s: "안녕".into() }),
            ]
        );
        assert!(plan(&[Action::Click { x: Some(1.0), y: None, button: MouseButton::Left, count: 1 }], G).is_err());
    }
}
