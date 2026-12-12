//! Platform-independent key / modifier types and the Win32 virtual-key tables.

use crate::sys::*;
use std::ops::{BitAnd, BitOr, BitOrAssign};

/// Keyboard modifier set (`CTRL | SHIFT | ALT`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const CTRL: Self = Self(1);
    pub const SHIFT: Self = Self(2);
    pub const ALT: Self = Self(4);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for Modifiers {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}
impl BitAnd for Modifiers {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// Physical-ish keys and mouse buttons (the original `WM_Key`).
///
/// Top-row digits are `D0..D9`, the numpad is `Num0..Num9`.
/// `Ex0..Ex29` cover the OEM virtual keys 0xDF..=0xFC.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub enum Key {
    #[default]
    Unknown,
    Esc,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    Tick,
    D0,
    D1,
    D2,
    D3,
    D4,
    D5,
    D6,
    D7,
    D8,
    D9,
    Minus,
    Equal,
    Backspace,
    Tab,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    LeftBracket,
    RightBracket,
    BackSlash,
    CapsLock,
    Semicolon,
    Quote,
    Return,
    Shift,
    Comma,
    Period,
    Slash,
    Ctrl,
    Alt,
    Space,
    Menu,
    ScrollLock,
    Pause,
    Insert,
    Home,
    PageUp,
    Delete,
    End,
    PageDown,
    Up,
    Left,
    Down,
    Right,
    Ex0,
    Ex1,
    Ex2,
    Ex3,
    Ex4,
    Ex5,
    Ex6,
    Ex7,
    Ex8,
    Ex9,
    Ex10,
    Ex11,
    Ex12,
    Ex13,
    Ex14,
    Ex15,
    Ex16,
    Ex17,
    Ex18,
    Ex19,
    Ex20,
    Ex21,
    Ex22,
    Ex23,
    Ex24,
    Ex25,
    Ex26,
    Ex27,
    Ex28,
    Ex29,
    NumLock,
    NumSlash,
    NumStar,
    NumMinus,
    NumPlus,
    NumPeriod,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    LeftMouseButton,
    MiddleMouseButton,
    RightMouseButton,
}

use Key::*;

const LETTERS: [Key; 26] = [
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
];
const DIGITS: [Key; 10] = [D0, D1, D2, D3, D4, D5, D6, D7, D8, D9];
const NUMPAD: [Key; 10] = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
const FKEYS: [Key; 24] = [
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20, F21,
    F22, F23, F24,
];
const EX: [Key; 30] = [
    Ex0, Ex1, Ex2, Ex3, Ex4, Ex5, Ex6, Ex7, Ex8, Ex9, Ex10, Ex11, Ex12, Ex13, Ex14, Ex15, Ex16,
    Ex17, Ex18, Ex19, Ex20, Ex21, Ex22, Ex23, Ex24, Ex25, Ex26, Ex27, Ex28, Ex29,
];

impl Key {
    /// Win32 virtual-key code -> [`Key`]. Unmapped codes give [`Key::Unknown`].
    pub fn from_vkey(vk: u32) -> Key {
        let vk = vk & 0xFF;
        match vk {
            0x41..=0x5A => LETTERS[(vk - 0x41) as usize],
            0x30..=0x39 => DIGITS[(vk - 0x30) as usize],
            0x60..=0x69 => NUMPAD[(vk - 0x60) as usize],
            0x70..=0x87 => FKEYS[(vk - 0x70) as usize],
            0xDF..=0xFC => EX[(vk - 0xDF) as usize],

            VK_SPACE => Space,
            VK_OEM_3 => Tick,
            VK_OEM_MINUS => Minus,
            VK_OEM_PLUS => Equal,
            VK_OEM_4 => LeftBracket,
            VK_OEM_6 => RightBracket,
            VK_OEM_1 => Semicolon,
            VK_OEM_7 => Quote,
            VK_OEM_COMMA => Comma,
            VK_OEM_PERIOD => Period,
            VK_OEM_2 => Slash,
            VK_OEM_5 => BackSlash,

            VK_TAB => Tab,
            VK_PAUSE => Pause,
            VK_ESCAPE => Esc,

            VK_UP => Up,
            VK_LEFT => Left,
            VK_DOWN => Down,
            VK_RIGHT => Right,

            VK_BACK => Backspace,
            VK_RETURN => Return,

            VK_DELETE => Delete,
            VK_INSERT => Insert,
            VK_PRIOR => PageUp,
            VK_NEXT => PageDown,
            VK_HOME => Home,
            VK_END => End,

            VK_CAPITAL => CapsLock,
            VK_NUMLOCK => NumLock,
            VK_SCROLL => ScrollLock,
            VK_APPS => Menu,

            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Ctrl,
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Shift,
            VK_MENU | VK_LMENU | VK_RMENU => Alt,

            VK_DIVIDE => NumSlash,
            VK_MULTIPLY => NumStar,
            VK_SUBTRACT => NumMinus,
            VK_ADD => NumPlus,
            VK_DECIMAL => NumPeriod,

            _ => Unknown,
        }
    }

    /// [`Key`] -> Win32 virtual-key code (0 for [`Key::Unknown`]).
    ///
    /// Modifier keys map to the generic `VK_SHIFT` / `VK_CONTROL` / `VK_MENU`.
    pub fn to_vkey(self) -> u32 {
        if let Some(i) = LETTERS.iter().position(|&k| k == self) {
            return 0x41 + i as u32;
        }
        if let Some(i) = DIGITS.iter().position(|&k| k == self) {
            return 0x30 + i as u32;
        }
        if let Some(i) = NUMPAD.iter().position(|&k| k == self) {
            return VK_NUMPAD0 + i as u32;
        }
        if let Some(i) = FKEYS.iter().position(|&k| k == self) {
            return VK_F1 + i as u32;
        }
        if let Some(i) = EX.iter().position(|&k| k == self) {
            return 0xDF + i as u32;
        }
        match self {
            Esc => VK_ESCAPE,
            Tick => VK_OEM_3,
            Minus => VK_OEM_MINUS,
            Equal => VK_OEM_PLUS,
            Backspace => VK_BACK,
            Tab => VK_TAB,
            LeftBracket => VK_OEM_4,
            RightBracket => VK_OEM_6,
            BackSlash => VK_OEM_5,
            CapsLock => VK_CAPITAL,
            Semicolon => VK_OEM_1,
            Quote => VK_OEM_7,
            Return => VK_RETURN,
            Shift => VK_SHIFT,
            Comma => VK_OEM_COMMA,
            Period => VK_OEM_PERIOD,
            Slash => VK_OEM_2,
            Ctrl => VK_CONTROL,
            Alt => VK_MENU,
            Space => VK_SPACE,
            Menu => VK_APPS,
            ScrollLock => VK_SCROLL,
            Pause => VK_PAUSE,
            Insert => VK_INSERT,
            Home => VK_HOME,
            PageUp => VK_PRIOR,
            Delete => VK_DELETE,
            End => VK_END,
            PageDown => VK_NEXT,
            Up => VK_UP,
            Left => VK_LEFT,
            Down => VK_DOWN,
            Right => VK_RIGHT,
            NumLock => VK_NUMLOCK,
            NumSlash => VK_DIVIDE,
            NumStar => VK_MULTIPLY,
            NumMinus => VK_SUBTRACT,
            NumPlus => VK_ADD,
            NumPeriod => VK_DECIMAL,
            LeftMouseButton => VK_LBUTTON,
            MiddleMouseButton => VK_MBUTTON,
            RightMouseButton => VK_RBUTTON,
            _ => 0,
        }
    }
}
