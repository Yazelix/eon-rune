//! `App::on_window_event`: the original winit event, seen before Rune's input dispatch.

use winit::{event::WindowEvent, event_loop::ActiveEventLoop};

use super::Host;
use crate::window::keys::map_mods;

impl Host {
    /// Runs `App::on_window_event` and applies its transaction. True when the caller must stop:
    /// the hook consumed an input event, or its requests finished, hid or closed the window.
    /// Lifecycle, focus, redraw and modifier events always continue to Rune's own handling.
    pub(super) fn before_window_event(&mut self, event_loop: &ActiveEventLoop, event: &WindowEvent) -> bool {
        let Some(w) = &self.win else { return false };
        let mods = match event {
            WindowEvent::ModifiersChanged(modifiers) => modifiers.state(),
            _ => self.mods,
        };
        let was_shown = self.life.shown();
        let Some((consumed, stale)) = self.app.run_window_event(&w.window, event, map_mods(mods)) else { return false };
        if consumed && consumable(event) && let Some(w) = self.win.as_mut() {
            w.timer_frame.no_longer_quiet();
            w.loop_frame.touched();
        }
        self.app.rt_mut().schedule_pending_wakes();
        self.clipboard.flush_core(self.app.rt_mut());
        self.shell(event_loop);
        let stopped = self.life.finished() || event_loop.exiting() || self.win.is_none()
            || (was_shown && !self.life.shown());
        if stale && !stopped && let Some(w) = &self.win {
            w.request_redraw();
        }
        self.win.is_none() || ((stopped || consumed) && consumable(event))
    }
}

/// Input the hook may take from Rune. Lifecycle, focus and modifier events are never consumable.
fn consumable(event: &WindowEvent) -> bool {
    matches!(event,
        WindowEvent::KeyboardInput { .. }
            | WindowEvent::Ime(_)
            | WindowEvent::CursorEntered { .. }
            | WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::Touch(_)
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::PanGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }
            | WindowEvent::TouchpadPressure { .. }
            | WindowEvent::AxisMotion { .. }
    )
}

#[cfg(test)]
test_group! { native =>
#[cfg(test)]
#[path = "hook_tests.rs"]
mod tests;
}

#[cfg(test)]
test_group! { native =>
#[cfg(all(test, target_os = "linux"))]
#[path = "geometry_native_tests.rs"]
mod geometry_native_tests;
}

#[cfg(test)]
test_group! { native =>
#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "attention_native_tests.rs"]
mod attention_native_tests;
}

#[cfg(test)]
test_group! { native =>
#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "skip_reason_native_tests.rs"]
mod skip_reason_native;
}

#[cfg(test)]
test_group! { native =>
#[cfg(all(test, target_os = "linux"))]
#[path = "device_loss_tests.rs"]
mod device_loss;
}
