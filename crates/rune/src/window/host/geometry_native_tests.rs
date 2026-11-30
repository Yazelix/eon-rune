//! Native witnesses of upstream `App::on_window_geometry` together with `App::on_window_event`:
//! creation and idle order, invalidation before input, idle close cleanup and recreation, and
//! the bound handle's focus-then-close order under `App::attention_wait`.
//! Each runs only inside the private Wayland (or X11) driver, never on the user's display.

use super::{ActiveEventLoop, Host, WindowEvent, tests::test_host};
use crate::{AppSpec, Tx, WindowGeometry, WindowHandle, WindowSpec, app::WindowRequest, time::Instant, tooling::Args,
    window::{AnyHost, WakeEvent, startup::Windows, surface::Redraw}};
use std::{sync::{Arc, Mutex}, time::Duration};
use winit::{application::ApplicationHandler, dpi::PhysicalPosition, event::StartCause, event_loop::ControlFlow, window::WindowId};

#[derive(Default)]
struct Seen {
    snapshots: Vec<WindowGeometry>,
    order: Vec<&'static str>,
    invalidated: bool,
    stale_inputs: usize,
    zero_events: usize,
    pointer_events: usize,
    scale_events: usize,
    receipts: Vec<&'static str>,
    close: bool,
}

fn observe(s: &mut Seen, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    s.snapshots.push(geometry);
    s.order.push("geometry");
    if s.close {
        tx.close_window();
    }
    false
}

fn test_windows(event_loop: &winit::event_loop::EventLoop<WakeEvent>, factory: crate::window::startup::Factory) -> Windows {
    Windows {
        factory: Some(factory),
        args: Args::default(),
        proxy: event_loop.create_proxy(),
        hosts: Vec::new(),
        gpu: std::rc::Rc::default(),
        any_shown: false,
        startup_error: None,
        display_error: None,
        wayland_wake: Default::default(),
        on_display_close: Vec::new(),
        display_watch: Default::default(),
        power_watch: Default::default(),
        free_overlay_slots: Vec::new(),
    }
}

#[test]
#[ignore = "requires isolated Wayland"]
fn native_geometry_creation_idle_and_event_order() {
    assert_eq!(crate::env::var("RUNE_GEOMETRY_TEST").as_deref(), Some("1"));
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    enum Phase {
        Admission,
        Resize,
    }
    struct Probe {
        phase: Phase,
        host: Host,
        closing: Host,
        deadline: Instant,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.closing.resume(el);
            assert!(self.closing.life.finished(), "creation callback close is applied before continuing");
            assert_eq!(self.closing.typed::<Seen>().rt.state.order, ["geometry"], "closed creation does not deliver focus");
            let h = &mut self.host;
            h.resume(el);
            assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), 1, "creation notifies once");
            assert!(!h.typed::<Seen>().rt.state.snapshots[0].has_output, "native output entry must occur after creation in this fixture");
            assert_eq!(h.typed::<Seen>().rt.state.order.first(), Some(&"geometry"), "geometry precedes initial focus");
            let actual = h.typed::<Seen>().rt.state.snapshots[0];
            let window = &h.win.as_ref().unwrap().window;
            let size = window.inner_size();
            assert_eq!(actual.physical_size, (size.width, size.height));
            assert_eq!(actual.scale_factor, window.scale_factor());
            assert_eq!(actual.has_output, window.current_monitor().is_some());
            let redraw = h.win.as_ref().unwrap().redraw.replace(Redraw::Idle);
            assert!(!h.idle_geometry(el));
            assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), 1, "unchanged idle is silent");
            assert!(matches!(h.win.as_ref().unwrap().redraw.get(), Redraw::Idle), "unchanged idle asks for no frame");
            h.win.as_ref().unwrap().redraw.set(redraw);
            // Inject a different last output fact; the actual native sample is unchanged.
            h.geometry_watch.observe(WindowGeometry { has_output: !actual.has_output, ..actual }, true);
            h.idle_geometry(el);
            assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), 2, "output alone changes the sample");
            assert_eq!(h.typed::<Seen>().rt.state.snapshots[1], actual);
            h.creation_geometry();
            assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), 3, "new lifetime forces the equal initial sample");
            let id = h.win.as_ref().unwrap().window.id();
            for size in [(0, 300), (300, 0)] {
                h.typed_mut::<Seen>().rt.state.invalidated = false;
                let before = (h.typed::<Seen>().rt.state.zero_events, h.typed::<Seen>().rt.state.pointer_events, h.typed::<Seen>().rt.state.receipts.len());
                h.handle_window_event(el, id, WindowEvent::Resized(winit::dpi::PhysicalSize::new(size.0, size.1)));
                h.handle_window_event(
                    el,
                    id,
                    WindowEvent::CursorMoved { device_id: winit::event::DeviceId::dummy(), position: PhysicalPosition::new(2.0, 3.0) },
                );
                assert_eq!(h.typed::<Seen>().rt.state.stale_inputs, 0, "each zero-size case invalidates before input");
                assert_eq!((h.typed::<Seen>().rt.state.zero_events, h.typed::<Seen>().rt.state.pointer_events), (before.0 + 1, before.1 + 1), "exact zero-size/input receipt counts");
                assert_eq!(&h.typed::<Seen>().rt.state.receipts[before.2..], &["zero", "input"], "exact zero-size/input receipt order");
            }
            println!("GEOMETRY READY initial={actual:?}");
        }
        fn user_event(&mut self, el: &ActiveEventLoop, event: WakeEvent) {
            self.host.handle_user_event(el, event);
        }
        fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let scale = matches!(&event, WindowEvent::ScaleFactorChanged { .. }) && self.host.win.as_ref().is_some_and(|w| w.window.id() == id);
            let before = (self.host.typed::<Seen>().rt.state.scale_events, self.host.typed::<Seen>().rt.state.pointer_events, self.host.typed::<Seen>().rt.state.receipts.len());
            if scale {
                self.host.typed_mut::<Seen>().rt.state.invalidated = false;
            }
            self.host.handle_window_event(el, id, event);
            if scale {
                self.host.handle_window_event(
                    el,
                    id,
                    WindowEvent::CursorMoved { device_id: winit::event::DeviceId::dummy(), position: PhysicalPosition::new(4.0, 5.0) },
                );
                assert_eq!(self.host.typed::<Seen>().rt.state.stale_inputs, 0, "native scale invalidates before input");
                assert_eq!((self.host.typed::<Seen>().rt.state.scale_events, self.host.typed::<Seen>().rt.state.pointer_events), (before.0 + 1, before.1 + 1));
                assert_eq!(&self.host.typed::<Seen>().rt.state.receipts[before.2..], &["scale", "input"], "native scale/input receipt order");
            }
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            let h = &mut self.host;
            h.about_to_wait(el);
            let g = *h.typed::<Seen>().rt.state.snapshots.last().unwrap();
            let expected = crate::env::var("RUNE_GEOMETRY_SCALE").unwrap().parse::<f64>().unwrap();
            let target = ((280.0 * expected) as u32, (180.0 * expected) as u32);
            if matches!(self.phase, Phase::Admission) && g.has_output && h.native_handle.is_ready() {
                assert!(h.typed::<Seen>().rt.state.snapshots[3..].iter().any(|sample| sample.has_output), "idle must observe real output entry");
                assert_ne!(g.physical_size, target, "resize witness must differ from the initial native size");
                let before = h.typed::<Seen>().rt.state.snapshots.len();
                h.native_handle.resize_instant((280.0, 180.0));
                assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), before, "a queued request is not applied geometry");
                self.phase = Phase::Resize;
            }
            if matches!(self.phase, Phase::Resize) && g.has_output && g.scale_factor == expected && g.physical_size == target {
                let count = h.typed::<Seen>().rt.state.snapshots.len();
                assert!(!h.idle_geometry(el));
                assert_eq!(h.typed::<Seen>().rt.state.snapshots.len(), count);
                if expected != 1.0 {
                    assert!(h.typed::<Seen>().rt.state.scale_events > 0, "fractional native scale event must be witnessed");
                }
                println!("GEOMETRY PASS final={g:?}");
                el.exit();
                return;
            }
            assert!(crate::time::now() < self.deadline, "native geometry did not arrive: {g:?}");
            el.set_control_flow(ControlFlow::WaitUntil(crate::time::now() + Duration::from_millis(20)));
        }
    }
    let event_loop = winit::event_loop::EventLoop::<WakeEvent>::with_user_event().with_wayland().with_any_thread(true).build().unwrap();
    let make = |name, app| test_host(WindowSpec::from_app(name, app), &event_loop, true);
    let app = crate::App::new(AppSpec::new("Native geometry", (300.0, 200.0), Seen::default, |_, _| crate::el()))
        .float_on_open()
        .window_options(crate::WindowOptions { min_size: Some((0.0, 0.0)), ..Default::default() })
        .on_window_geometry(observe)
        .on_focus(|s, _, _| s.order.push("focus"))
        .on_window_event(|s, _, event, _| {
            match event {
                WindowEvent::Resized(size) if size.width == 0 || size.height == 0 => {
                    s.invalidated = true;
                    s.zero_events += 1;
                    s.receipts.push("zero");
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    s.invalidated = true;
                    s.scale_events += 1;
                    s.receipts.push("scale");
                }
                WindowEvent::CursorMoved { .. } => {
                    s.stale_inputs += usize::from(!s.invalidated);
                    s.pointer_events += 1;
                    s.receipts.push("input");
                }
                _ => {}
            }
            true
        });
    let host = make("geometry", app);
    let closing = make(
        "closing",
        crate::App::new(AppSpec::new("Closing geometry", (100.0, 100.0), || Seen { close: true, ..Default::default() }, |_, _| crate::el()))
            .on_window_geometry(observe)
            .on_focus(|s, _, _| s.order.push("focus")),
    );
    let deadline = crate::time::now() + Duration::from_secs(10);
    event_loop.run_app(&mut Probe { phase: Phase::Admission, host, closing, deadline }).unwrap();
}

#[cfg(rune_x11)]
#[test]
#[ignore = "requires isolated X11"]
fn native_geometry_hidden_creation_keeps_applied_viewport() {
    assert_eq!(crate::env::var("RUNE_GEOMETRY_X11_TEST").as_deref(), Some("1"));
    use winit::platform::x11::EventLoopBuilderExtX11;
    struct Probe {
        host: Host,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            let h = &mut self.host;
            h.resume(el);
            assert!(!h.life.shown() && !h.life.finished() && h.win.is_some(), "hidden creation retains its native window");
            let window = &h.win.as_ref().unwrap().window;
            let size = window.inner_size();
            assert_eq!((size.width, size.height), (620, 360), "the native resize in on_window was applied");
            let scale = window.scale_factor() as f32;
            let applied = (size.width as f32 / scale, size.height as f32 / scale);
            assert_eq!(h.app.rt().window_viewport(), applied, "hidden creation synchronizes current native viewport");
            h.show(el);
            assert!(h.life.shown());
            assert_eq!(h.app.rt().window_viewport(), applied, "a later show retains applied geometry");
            println!("HIDDEN CREATION PASS viewport={applied:?}");
            el.exit();
        }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }
    let event_loop = winit::event_loop::EventLoop::<WakeEvent>::with_user_event().with_x11().with_any_thread(true).build().unwrap();
    let app = crate::App::new(AppSpec::new("Hidden geometry", (300.0, 200.0), || Seen { close: true, ..Default::default() }, |_, _| crate::el()))
        .keep_running()
        .window_options(crate::WindowOptions { min_size: Some((0.0, 0.0)), ..Default::default() })
        .on_window(|handle| {
            let window = handle.native.window.lock().unwrap().upgrade().unwrap();
            let _applied = window.request_inner_size(winit::dpi::PhysicalSize::new(620, 360));
        })
        .on_window_geometry(observe);
    let host = test_host(WindowSpec::from_app("hidden", app), &event_loop, false);
    event_loop.run_app(&mut Probe { host }).unwrap();
}

/// `App::attention_wait`: a focus and a close sent together on one bound handle run in order,
/// the close only after the compositor has processed the focus.
#[test]
#[ignore = "requires isolated Wayland"]
fn native_bound_focus_close_dispatch() {
    assert_eq!(crate::env::var("RUNE_GEOMETRY_TEST").as_deref(), Some("1"));
    crate::orderly_exit();
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    struct Probe {
        windows: Windows,
        handle: Arc<Mutex<Option<WindowHandle>>>,
        trace: Arc<Mutex<Vec<&'static str>>>,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
            self.windows.new_events(el, cause);
        }
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.windows.resumed(el);
            let handle = self.handle.lock().unwrap().clone().unwrap();
            handle.request_attention();
            handle.focus();
            handle.close();
        }
        fn user_event(&mut self, el: &ActiveEventLoop, event: WakeEvent) {
            let kind = match &event {
                WakeEvent::Attention(..) => Some("attention-complete"),
                WakeEvent::Focus(..) => Some("focus-complete"),
                WakeEvent::Window(_, WindowRequest::Close, _) => Some("close-complete"),
                _ => None,
            };
            self.windows.user_event(el, event);
            if let Some(kind) = kind {
                self.trace.lock().unwrap().push(kind);
            }
        }
        fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            self.windows.window_event(el, id, event);
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            self.windows.about_to_wait(el);
        }
        fn exiting(&mut self, el: &ActiveEventLoop) {
            self.windows.exiting(el);
            self.trace.lock().unwrap().push("loop-exit");
        }
    }
    let event_loop = winit::event_loop::EventLoop::<WakeEvent>::with_user_event().with_wayland().with_any_thread(true).build().unwrap();
    let trace = Arc::new(Mutex::new(Vec::new()));
    let state = trace.clone();
    let handle = Arc::new(Mutex::new(None));
    let created = handle.clone();
    let app = crate::App::new(AppSpec::new("Bound FIFO", (300.0, 200.0), || Arc::new(Mutex::new(Vec::<&'static str>::new())), |_, _| crate::el()))
        .attention_wait(Duration::from_secs(5))
        .init(move || state)
        .on_close(|s, _| s.lock().unwrap().push("close-hook"));
    let windows = test_windows(&event_loop, Box::new(move |_| {
        vec![WindowSpec::from_app("fifo", app).on_created(move |h| *created.lock().unwrap() = Some(h)).boxed()]
    }));
    let mut probe = Probe { windows, handle, trace: trace.clone() };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.windows.hosts.iter().all(Option::is_none), "finished native host was cleaned up");
    assert_eq!(*trace.lock().unwrap(), ["attention-complete", "focus-complete", "close-hook", "close-complete", "loop-exit"], "bound native dispatch, close and loop-exit order");
    println!("BOUND FIFO PASS");
}

#[test]
#[ignore = "requires isolated Wayland"]
fn native_geometry_idle_close_exits_without_wakes() {
    assert_eq!(crate::env::var("RUNE_GEOMETRY_TEST").as_deref(), Some("1"));
    crate::orderly_exit();
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    struct Probe {
        windows: Windows,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
            self.windows.new_events(el, cause);
        }
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.windows.resumed(el);
        }
        fn user_event(&mut self, el: &ActiveEventLoop, event: WakeEvent) {
            self.windows.user_event(el, event);
        }
        fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            self.windows.window_event(el, id, event);
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            self.windows.about_to_wait(el);
            assert!(!self.windows.hosts.iter().flatten().any(|h| h.finished()), "idle close cleaned before sleeping");
        }
        fn exiting(&mut self, el: &ActiveEventLoop) {
            self.windows.exiting(el);
        }
    }
    let event_loop = winit::event_loop::EventLoop::<WakeEvent>::with_user_event().with_wayland().with_any_thread(true).build().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = seen.clone();
    let app = crate::App::new(AppSpec::new("Idle close", (300.0, 200.0), || Arc::new(Mutex::new(Vec::<WindowGeometry>::new())), |_, _| crate::el()))
        .init(move || state)
        .on_window_geometry(|s, g, tx| {
            let mut seen = s.lock().unwrap();
            let idle = !seen.is_empty();
            if idle {
                assert_ne!(seen[0], g, "native geometry changed on idle");
            }
            seen.push(g);
            if idle {
                println!("IDLE CLOSE REQUEST");
                tx.close_window();
            }
            false
        });
    let windows = test_windows(&event_loop, Box::new(move |_| vec![WindowSpec::from_app("idle-close", app).boxed()]));
    let mut probe = Probe { windows };
    event_loop.run_app(&mut probe).unwrap();
    assert!(probe.windows.hosts.iter().all(Option::is_none));
    assert_eq!(seen.lock().unwrap().len(), 2, "creation then changed idle sample");
    println!("IDLE CLOSE PASS");
}

#[test]
#[ignore = "requires isolated Wayland"]
fn native_shared_creation_forces_geometry_before_draw_and_recreation() {
    assert_eq!(crate::env::var("RUNE_GEOMETRY_TEST").as_deref(), Some("1"));
    crate::orderly_exit();
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    #[derive(Default)]
    struct Created {
        geometry: Vec<WindowGeometry>,
        order: Vec<&'static str>,
    }
    enum Phase { Waiting(Instant), Done }
    struct Probe {
        host: Host,
        seen: Arc<Mutex<Created>>,
        phase: Phase,
    }
    impl ApplicationHandler<WakeEvent> for Probe {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            self.host.resume(el);
            assert_eq!(self.seen.lock().unwrap().order, ["created", "window", "geometry"]);
        }
        fn user_event(&mut self, el: &ActiveEventLoop, event: WakeEvent) {
            self.host.handle_user_event(el, event);
        }
        fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            self.host.handle_window_event(el, id, event);
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            self.host.about_to_wait(el);
            let Phase::Waiting(deadline) = self.phase else { return };
            let ready = self.seen.lock().unwrap().order.contains(&"ready");
            assert!(crate::time::now() < deadline, "shared creation never reached its first frame");
            if !ready { return; }
            {
                let seen = self.seen.lock().unwrap();
                assert!(seen.order.contains(&"draw"));
                let mut awaiting_geometry = false;
                for mark in &seen.order {
                    match *mark {
                        "window" => awaiting_geometry = true,
                        "geometry" => awaiting_geometry = false,
                        "draw" | "focus" => assert!(!awaiting_geometry, "geometry precedes draw/focus: {:?}", seen.order),
                        _ => {}
                    }
                }
            }
            let actual = self.seen.lock().unwrap().geometry[0];
            let h = &mut self.host;
            h.app.rt_mut().a11y_activate("Shared creation");
            h.app.with_driver(&mut |rt, app| { rt.frame(app, 0.0); });
            assert!(h.app.rt().find("proxy").is_some());
            h.hide(el);
            assert!(h.win.is_none(), "Wayland recreation must allocate a new native window");
            h.try_create(el, None, false).unwrap();
            h.app.with_driver(&mut |rt, app| { rt.frame(app, 0.0); });
            assert!(h.app.rt().find("proxy").is_none(), "recreated window must start with AT inactive");
            let seen = self.seen.lock().unwrap();
            assert_eq!(seen.geometry.first(), Some(&actual));
            assert_eq!(seen.geometry.last(), Some(&actual), "equal native recreation forces its initial geometry");
            assert_eq!(seen.order.iter().filter(|mark| **mark == "window").count(), 2, "recreation runs on_window again");
            self.phase = Phase::Done;
            println!("SHARED CREATION PASS {:?}", seen.order);
            el.exit();
        }
    }
    let event_loop = winit::event_loop::EventLoop::<WakeEvent>::with_user_event().with_wayland().with_any_thread(true).build().unwrap();
    let seen = Arc::new(Mutex::new(Created::default()));
    let state = seen.clone();
    let window = seen.clone();
    let drawn = seen.clone();
    let ready = seen.clone();
    let created = seen.clone();
    let app = crate::App::new(AppSpec::new("Shared creation", (300.0, 200.0), || Arc::new(Mutex::new(Created::default())), |_, cx| {
        crate::el().children(cx.a11y_active().then(|| crate::el().size(20.0, 20.0).key("proxy").role("button").label("Proxy")))
    }))
        .init(move || state)
        .keep_running()
        .float_on_open()
        .on_window(move |_| window.lock().unwrap().order.push("window"))
        .on_window_geometry(|s, geometry, _| {
            let mut seen = s.lock().unwrap();
            seen.geometry.push(geometry);
            seen.order.push("geometry");
            false
        })
        .on_focus(|s, focus, _| s.lock().unwrap().order.push(if focus { "focus" } else { "blur" }))
        .on_frame_drawn(move |_| drawn.lock().unwrap().order.push("draw"))
        .on_ready(move |_| ready.lock().unwrap().order.push("ready"));
    let spec = WindowSpec::from_app("shared-creation", app).on_created(move |_| created.lock().unwrap().order.push("created"));
    let host = test_host(spec, &event_loop, true);
    let phase = Phase::Waiting(crate::time::now() + Duration::from_secs(10));
    event_loop.run_app(&mut Probe { host, seen, phase }).unwrap();
}
