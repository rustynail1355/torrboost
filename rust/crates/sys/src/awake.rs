//! Не дать компьютеру уснуть, пока идёт фильм.

use crate::os;
use std::marker::PhantomData;

/// Запрет сна. Windows помнит его за потоком, поэтому и включать, и снимать должен один и тот же:
/// в другой поток `Awake` не передать. Уничтожен — запрета нет. Экран гаснет как обычно. Вне Windows
/// ничего не делает.
#[derive(Default)]
pub struct Awake {
    on: bool,
    here: PhantomData<*const ()>,
}

impl Awake {
    /// `true` — запрет только что появился или снят.
    pub fn set(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.on, on) != on && os::awake(on)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}
