//! Live voice capture controls, activity meters, and interruption presentation.
//! Meter samples remain bounded; App routes shortcuts to the voice owner.

use super::*;

#[allow(unused_variables, clippy::unused_self)]
impl ChatWidget {
    pub(crate) fn realtime_microphone_shortcut_available(&self) -> bool {
        false
    }

    pub(in crate::chatwidget) fn realtime_microphone_is_listening(&self) -> bool {
        false
    }

    pub(crate) fn refresh_realtime_microphone_level(&mut self) {}

    pub(in crate::chatwidget) fn update_realtime_footer(&mut self) {}
}

