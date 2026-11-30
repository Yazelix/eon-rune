//! `Frame::device_loss`: a native window's frames carry their own device's loss signal, and a
//! `GpuLossPolicy::Recover` window wakes once when that device is reported lost.

use super::{Host, tests::test_host};
use crate::{App, AppSpec, WindowSpec, window::WakeEvent};
use std::sync::Arc;
use winit::{application::ApplicationHandler, event::{DeviceId, WindowEvent}, event_loop::{ActiveEventLoop, EventLoop}, platform::wayland::EventLoopBuilderExtWayland, window::WindowId};

#[cfg(feature = "test-gpu-noop")]
mod recover {
    use crate::app::SharedCore;
    use crate::render::loss_latch::{GpuLossPolicy, TerminalLoss};
    use crate::window::host::gpu_loss::DeviceLossWake;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    /// A shared core whose wakes `count` counts, from zero.
    fn counted() -> (Arc<SharedCore>, Arc<AtomicUsize>) {
        let shared = Arc::new(SharedCore::default());
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        // Connecting wakes once for requests made before it.
        shared.connect(Arc::new(move || { count.fetch_add(1, Ordering::Relaxed); }));
        wakes.store(0, Ordering::Relaxed);
        shared.take_window();
        (shared, wakes)
    }

    #[test]
    fn a_recovering_window_wakes_once_on_its_devices_loss() {
        let gpu = crate::render::Gpu::test_noop();
        let renderer = || crate::render::Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
        let recover = TerminalLoss::new(GpuLossPolicy::Recover, None);

        let (shared, wakes) = counted();
        let mut window = DeviceLossWake::new(&shared);
        let mut ui = renderer();
        // Binding again (a reattach to the same device) replaces the hook rather than adding one.
        for _ in 0..2 { window.bind(&recover, &gpu, &mut ui); }
        let signal = ui.device_loss.clone().expect("a bound renderer carries its device's signal");
        assert!(!signal.is_lost());

        // A closed window's hook goes with it; a Terminal window's latch wakes it instead.
        let (closed, closed_wakes) = counted();
        drop({
            let mut gone = DeviceLossWake::new(&closed);
            gone.bind(&recover, &gpu, &mut renderer());
            gone
        });
        let (latched, latched_wakes) = counted();
        let mut terminal = DeviceLossWake::new(&latched);
        let mut terminal_ui = renderer();
        terminal.bind(&TerminalLoss::new(GpuLossPolicy::Terminal, None), &gpu, &mut terminal_ui);
        assert!(terminal_ui.device_loss.is_some());

        gpu.device.destroy();
        rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
        assert!(gpu.is_lost());
        assert!(signal.is_lost());
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(shared.take_window().woken);
        assert_eq!((closed_wakes.load(Ordering::Relaxed), latched_wakes.load(Ordering::Relaxed)), (0, 0));

        // Binding to a device already lost wakes at once.
        let (late, late_wakes) = counted();
        DeviceLossWake::new(&late).bind(&recover, &gpu, &mut renderer());
        assert_eq!(late_wakes.load(Ordering::Relaxed), 1);
        assert!(late.take_window().woken);
    }
}

#[derive(Default)]
struct Seen {
    raw_on_lost_target: bool,
    target: Option<(crate::compose::DeviceKey, crate::DeviceLoss)>,
}

struct DeviceProbe;

impl crate::Compositor<Seen> for DeviceProbe {
    fn render(&mut self, frame: &mut crate::Frame<'_, Seen>) {
        let Some(loss) = frame.device_loss() else {
            panic!("native frame loss signal");
        };
        frame.rt.state.target = Some((frame.device_key(), loss));
        frame.draw_ui();
    }
}

fn host(event_loop: &EventLoop<WakeEvent>) -> Host {
    let spec = AppSpec::new("Device loss probe", (200., 100.), Seen::default, |_, _| crate::el());
    let app = App::new(spec).keep_running().compositor(DeviceProbe)
        .on_window_event(|seen, _, _, _| {
            seen.raw_on_lost_target |= seen.target.as_ref().is_some_and(|(_, loss)| loss.is_lost());
            false
        });
    test_host(WindowSpec::from_app("device-loss", app), event_loop, true)
}

#[test]
#[ignore = "requires a private headless Wayland session, a Vulkan adapter and RUNE_DEVICE_LOSS_NATIVE=1"]
#[allow(clippy::disallowed_methods, reason = "explicit isolation gate for native test")]
fn native_recovering_window_frames_carry_their_devices_loss() {
    assert_eq!(std::env::var("RUNE_DEVICE_LOSS_NATIVE").as_deref(), Ok("1"));
    assert_eq!(std::env::var("RUNE_CPU_FIRST").as_deref(), Ok("0"));
    assert!(std::env::var_os("DISPLAY").is_none());
    struct Probe { host: Host, ran: bool }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn exiting(&mut self, _: &ActiveEventLoop) {
            crate::platform::wayland::teardown::shutdown_globals();
        }
        fn resumed(&mut self, active: &ActiveEventLoop) {
            let host = &mut self.host;
            host.resume(active);
            host.draw(false);
            let gpu = host.gpu.as_ref().unwrap().0.clone();
            let id = host.win.as_ref().unwrap().window.id();
            let (key, signal) = host.typed::<Seen>().rt.state.target.clone().expect("initial frame");
            assert!(!signal.is_lost());
            host.shared.take_window();
            gpu.device.destroy();
            // wgpu reports a destroyed Vulkan device on its next maintain.
            rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
            assert!(gpu.is_lost(), "the recovery control needs a reported device loss");
            assert!(signal.is_lost() && host.shared.take_window().woken);
            host.handle_window_event(active, id, WindowEvent::CursorEntered { device_id: DeviceId::dummy() });
            assert!(host.typed::<Seen>().rt.state.raw_on_lost_target);
            assert!(!host.poll_gpu_loss());
            assert!(host.replace_lost_surface());
            assert!(!Arc::ptr_eq(&gpu, &host.gpu.as_ref().unwrap().0));
            assert_eq!(host.win.as_ref().unwrap().window.id(), id);
            host.draw(false);
            let (new_key, new_signal) = host.typed::<Seen>().rt.state.target.clone().expect("replacement frame");
            assert_ne!(new_key, key);
            assert!(!new_signal.is_lost() && signal.is_lost());
            self.ran = true;
            active.exit();
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }
    let mut builder = EventLoop::<WakeEvent>::with_user_event();
    builder.with_wayland().with_any_thread(true);
    let event_loop = builder.build().unwrap();
    let mut probe = Probe { host: host(&event_loop), ran: false };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.ran);
    println!("DEVICE LOSS PASS");
}
