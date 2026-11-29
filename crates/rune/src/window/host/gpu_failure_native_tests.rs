use super::{Host, tests::test_host};
use crate::{App, AppSpec, WindowSpec, window::WakeEvent};
use winit::{application::ApplicationHandler, event::{DeviceId, WindowEvent}, event_loop::{ActiveEventLoop, EventLoop}, platform::wayland::EventLoopBuilderExtWayland, window::WindowId};

#[derive(Default)]
struct Seen {
    raw: usize,
    geometry: usize,
    polls: usize,
    closed: usize,
    target: Option<(crate::compose::DeviceKey, crate::DeviceLoss)>,
    raw_on_lost_target: bool,
    present_fault: Option<PresentFault>,
}

struct PresentFault {
    window: Option<std::sync::Arc<winit::window::Window>>,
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

fn host(event_loop: &EventLoop<WakeEvent>, terminal: bool) -> Host {
    let mut spec = AppSpec::new("GPU failure probe", (200., 100.), Seen::default, |_, _| crate::el());
    spec.poll = Some(|seen, _, _| { seen.polls += 1; false });
    let app = App::new(spec).keep_running().compositor(DeviceProbe)
        .on_window_event(|seen, _, _, _| {
            seen.raw += 1;
            seen.raw_on_lost_target |= seen.target.as_ref().is_some_and(|(_, loss)| loss.is_lost());
            false
        })
        .on_window_geometry(|seen, _, _| { seen.geometry += 1; false })
        .on_close(|seen, _| { seen.closed += 1; });
    let app = if terminal { app.terminal_gpu_loss() } else { app };
    test_host(WindowSpec::from_app("gpu-failure", app), event_loop, true)
}

#[test]
#[ignore = "requires private headless Wayland and Vulkan"]
#[allow(clippy::disallowed_methods, reason = "native test checks the isolation guard")]
fn native_terminal_window_and_same_device_surface_control() {
    assert_eq!(std::env::var("RUNE_GPU_FAILURE_NATIVE").as_deref(), Ok("1"));
    assert_eq!(std::env::var("RUNE_CPU_FIRST").as_deref(), Ok("0"));
    assert!(std::env::var_os("DISPLAY").is_none());
    struct Probe { terminal: Host, recover: Host, ran: bool }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn resumed(&mut self, active: &ActiveEventLoop) {
            let host = &mut self.terminal;
            host.resume(active);
            let gpu = host.gpu.as_ref().unwrap().0.clone();
            host.win.as_mut().unwrap().surface_ok = false;
            assert!(host.replace_lost_surface());
            assert!(std::sync::Arc::ptr_eq(&gpu, &host.gpu.as_ref().unwrap().0));

            let id = host.win.as_ref().unwrap().window.id();
            let counts = (host.typed::<Seen>().rt.state.raw, host.typed::<Seen>().rt.state.geometry);
            gpu.failure.record("injected device failure".into());
            host.handle_window_event(active, id, WindowEvent::CursorEntered { device_id: DeviceId::dummy() });
            assert!(host.win.is_none() && host.gpu.is_none());
            assert_eq!(host.shared.window_error().as_deref(), Some("injected device failure"));
            let now = crate::time::now();
            host.open(active, None, now);
            host.show(active, now);
            host.draw(false);
            assert!(host.sample_geometry(active, false));
            assert_eq!((host.typed::<Seen>().rt.state.raw, host.typed::<Seen>().rt.state.geometry), counts);
            assert!(host.win.is_none() && host.gpu.is_none());
            let polls = host.typed::<Seen>().rt.state.polls;
            host.poll_hidden(active, false);
            assert!(host.typed::<Seen>().rt.state.polls > polls);
            assert_eq!(host.typed::<Seen>().rt.state.closed, 0);

            let host = &mut self.recover;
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
            assert!(!host.gpu_failed());
            assert!(host.replace_lost_surface());
            assert!(!std::sync::Arc::ptr_eq(&gpu, &host.gpu.as_ref().unwrap().0));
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
    let mut probe = Probe { terminal: host(&event_loop, true), recover: host(&event_loop, false), ran: false };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.ran);
    println!("terminal-gpu-loss-native: pass");
}

#[test]
#[ignore = "requires a private Wayland CPU-first window"]
#[allow(clippy::disallowed_methods, reason = "native test checks the isolation guard")]
fn linux_cpu_window_handles_failed_gpu_start_by_policy() {
    use crate::window::linux::handover::{GpuJob, SurfaceMode};
    assert_eq!(std::env::var("RUNE_GPU_FAILURE_NATIVE").as_deref(), Ok("1"));
    assert_eq!(std::env::var("RUNE_CPU_FIRST").as_deref(), Ok("only"));
    assert!(std::env::var_os("DISPLAY").is_none());
    struct Probe { terminal: Host, recover: Host, ran: bool }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn resumed(&mut self, active: &ActiveEventLoop) {
            assert!(!crate::render::warm_gpu_made(), "this fixture must start with no GPU device");
            for (host, terminal) in [(&mut self.terminal, true), (&mut self.recover, false)] {
                host.resume(active);
                host.draw(false);
                assert!(host.gpu.is_none());
                let win = host.win.as_mut().expect("CPU-first window created");
                assert!(win.first_frame.ready(), "the CPU frame was presented before the failure");
                let SurfaceMode::Cpu { job, .. } = &mut win.native.mode else {
                    panic!("the test needs the CPU startup path");
                };
                // Model the completion event from a worker to which every adapter refused a device.
                *job = GpuJob::Building { tries: 1, latest: Default::default() };
                host.gpu_ready();
                if terminal {
                    assert!(host.win.is_none() && host.gpu.is_none());
                    assert_eq!(host.shared.window_error().as_deref(), Some("no GPU gave a device"));
                    assert_eq!(host.typed::<Seen>().rt.state.closed, 0);
                } else {
                    let win = host.win.as_ref().expect("default recovery retains the CPU window");
                    assert!(matches!(win.native.mode,
                        SurfaceMode::Cpu { job: GpuJob::Waiting { tries: 1, retry_at: Some(_) }, .. }));
                    assert!(host.shared.window_error().is_none());
                }
                host.release();
            }
            self.ran = true;
            active.exit();
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }
    let mut builder = EventLoop::<WakeEvent>::with_user_event();
    builder.with_wayland().with_any_thread(true);
    let event_loop = builder.build().unwrap();
    let mut probe = Probe { terminal: host(&event_loop, true), recover: host(&event_loop, false), ran: false };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.ran);
    println!("terminal-gpu-cpu-first: pass");
}

#[test]
#[ignore = "requires private headless Wayland and Vulkan"]
#[allow(clippy::disallowed_methods, reason = "native test checks the isolation guard")]
fn native_during_present_loss_recovers_through_event_loop() {
    use crate::{FrameOutcome, FrameSkip, frame::encoded::FrameReports, time::Instant, window::AnyHost};
    use std::{cell::Cell, rc::Rc, time::Duration};
    use winit::{event::StartCause, event_loop::ControlFlow};

    assert_eq!(std::env::var("RUNE_GPU_FAILURE_NATIVE").as_deref(), Ok("1"));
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
        fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause) {
            self.host.new_events(active, cause);
        }
        fn resumed(&mut self, active: &ActiveEventLoop) { self.host.resumed(active); }
        fn user_event(&mut self, active: &ActiveEventLoop, event: WakeEvent) {
            self.host.user_event(active, event);
        }
        fn window_event(&mut self, active: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            if !self.host.owns(id) { return; }
            self.redraws += usize::from(matches!(event, WindowEvent::RedrawRequested));
            self.host.window_event(active, id, event);
            if let Some(attempt) = &mut self.attempt && attempt.signal.is_lost() {
                attempt.redraws_at_loss.get_or_insert(self.redraws);
            }
        }
        fn about_to_wait(&mut self, active: &ActiveEventLoop) {
            let animating = self.host.about_to_wait(active);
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
    let mut host = host(&event_loop, false);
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
}
