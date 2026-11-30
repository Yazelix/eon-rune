//! `Frame::device_loss`: a native window's frames carry their own device's loss signal, and a
//! `GpuLossPolicy::Recover` window wakes once when that device is reported lost, and on Wayland
//! recovers through the event loop from a loss during present.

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
    present_fault: Option<PresentFault>,
}

/// Loses the device inside the next frame, after winit's `pre_present_notify` when armed with
/// the window (so winit waits for a frame callback that never comes).
struct PresentFault {
    window: Option<Arc<winit::window::Window>>,
}

struct DeviceProbe;

impl crate::Compositor<Seen> for DeviceProbe {
    fn render(&mut self, frame: &mut crate::Frame<'_, Seen>) {
        let Some(loss) = frame.device_loss() else {
            panic!("native frame loss signal");
        };
        if let Some(fault) = frame.rt.state.present_fault.take() {
            eprintln!("rune-present-loss: injecting during encode, armed={}", fault.window.is_some());
            if let Some(window) = fault.window { window.pre_present_notify(); }
            frame.device.destroy();
            rune_gpu::health::poll(frame.device, wgpu::PollType::Poll).ok();
            assert!(loss.is_lost(), "the fault must be visible before submit");
            return;
        }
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

#[test]
#[ignore = "requires a private headless Wayland session, a Vulkan adapter, RUNE_DEVICE_LOSS_NATIVE=1 and RUNE_PRESENT_LOSS_ARMED"]
#[allow(clippy::disallowed_methods, reason = "explicit isolation gate for native test")]
fn native_during_present_loss_recovers_through_event_loop() {
    use crate::{FrameOutcome, FrameSkip, frame::encoded::FrameReports, time::Instant, window::AnyHost};
    use std::{cell::Cell, rc::Rc, time::Duration};
    use winit::{event::StartCause, event_loop::ControlFlow};

    assert_eq!(std::env::var("RUNE_DEVICE_LOSS_NATIVE").as_deref(), Ok("1"));
    assert_eq!(std::env::var("RUNE_CPU_FIRST").as_deref(), Ok("0"));
    assert!(std::env::var_os("DISPLAY").is_none());
    let armed = match std::env::var("RUNE_PRESENT_LOSS_ARMED").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => panic!("select a native loss leg"),
    };

    struct Attempt {
        id: WindowId,
        key: crate::compose::DeviceKey,
        signal: crate::DeviceLoss,
        // Drawn and Surface-skip counts before injecting the fault.
        counts: (usize, usize),
        redraws_at_loss: Option<usize>,
        deadline: Instant,
    }
    struct Probe {
        host: Host,
        armed: bool,
        counts: Rc<Cell<(usize, usize)>>,
        redraws: usize,
        attempt: Option<Attempt>,
        passed: bool,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn exiting(&mut self, _: &ActiveEventLoop) {
            crate::platform::wayland::teardown::shutdown_globals();
        }
        fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause) {
            self.host.new_events(active, cause);
        }
        fn resumed(&mut self, active: &ActiveEventLoop) { AnyHost::resumed(&mut self.host, active); }
        fn user_event(&mut self, active: &ActiveEventLoop, event: WakeEvent) {
            AnyHost::user_event(&mut self.host, active, event);
        }
        fn window_event(&mut self, active: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            if !self.host.owns(id) { return; }
            self.redraws += usize::from(matches!(event, WindowEvent::RedrawRequested));
            AnyHost::window_event(&mut self.host, active, id, event);
            if let Some(attempt) = &mut self.attempt && attempt.signal.is_lost() {
                attempt.redraws_at_loss.get_or_insert(self.redraws);
            }
        }
        fn about_to_wait(&mut self, active: &ActiveEventLoop) {
            let animating = AnyHost::about_to_wait(&mut self.host, active);
            let now = crate::time::now();
            self.host.turn_ends(active, now);
            let (drawn, skips) = self.counts.get();
            if let Some(attempt) = &self.attempt {
                assert!(now < attempt.deadline, "native recovery timed out (loss reported: {})", attempt.signal.is_lost());
                if let Some((key, signal)) = &self.host.typed::<Seen>().rt.state.target
                    && *key != attempt.key && drawn > attempt.counts.0
                {
                    assert!(attempt.signal.is_lost() && !signal.is_lost());
                    assert_eq!(self.host.win.as_ref().unwrap().window.id(), attempt.id);
                    assert!(skips > attempt.counts.1, "the failed frame must report a surface skip");
                    assert_eq!(drawn, attempt.counts.0 + 1, "only the replacement frame drew");
                    let redraws = self.redraws - attempt.redraws_at_loss.unwrap();
                    assert_eq!(redraws > 0, !self.armed, "{redraws} redraws reached the host after loss");
                    assert!(self.host.shared.window_error().is_none());
                    self.passed = true;
                    eprintln!("rune-present-loss: replacement drawn on {key:?} after {redraws} redraws");
                    active.exit();
                    return;
                }
            } else if drawn != 0 {
                let (key, signal) = self.host.typed::<Seen>().rt.state.target.clone().unwrap();
                assert!(!signal.is_lost());
                let win = self.host.win.as_ref().unwrap();
                let window = win.window.clone();
                win.request_redraw();
                self.attempt = Some(Attempt { id: window.id(), key, signal, counts: (drawn, skips), redraws_at_loss: None, deadline: now + Duration::from_secs(30) });
                self.host.typed_mut::<Seen>().rt.state.present_fault = Some(PresentFault {
                    window: self.armed.then_some(window),
                });
            }
            let deadline = self.host.wake_deadline().into_iter()
                .chain(self.attempt.as_ref().map(|attempt| attempt.deadline)).min();
            active.set_control_flow(if animating { ControlFlow::Poll } else {
                deadline.map_or(ControlFlow::Wait, |at| ControlFlow::WaitUntil(crate::time::for_winit(at)))
            });
        }
    }

    let mut builder = EventLoop::<WakeEvent>::with_user_event();
    builder.with_wayland().with_any_thread(true);
    let event_loop = builder.build().unwrap();
    let mut host = host(&event_loop);
    let counts = Rc::new(Cell::new((0, 0)));
    let receipts = counts.clone();
    host.frame_reports = FrameReports::new(Some(Box::new(move |receipt| {
        let (drawn, skipped) = receipts.get();
        receipts.set((
            drawn + usize::from(receipt.outcome() == FrameOutcome::Drawn),
            skipped + usize::from(receipt.skipped() == Some(FrameSkip::Surface)),
        ));
    })), None);
    let mut probe = Probe { host, armed, counts, redraws: 0, attempt: None, passed: false };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.passed);
    println!("PRESENT LOSS PASS");
}
