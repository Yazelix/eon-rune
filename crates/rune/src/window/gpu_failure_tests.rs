use super::*;

#[test]
fn terminal_transition_reports_the_first_failure_and_stops_once() {
    let latch = Arc::new(Failure::default());
    let mut policy = Policy::Terminal(latch.clone());
    policy.record("worker failed");
    assert_eq!(policy.observe(None), Err("worker failed".into()));
    assert!(matches!(policy, Policy::Terminal(_)));
    assert_eq!(policy.stop("later failure".into()).as_deref(), Some("worker failed"));
    assert!(matches!(policy, Policy::Failed));
    assert_eq!(policy.stop("duplicate".into()), None);
    assert!(policy.observe(None).is_err());
    assert_eq!(latch.message().as_deref(), Some("worker failed"));
}

#[test]
fn recover_is_the_default_and_handle_sees_its_opted_in_latch() {
    let mut policy = Policy::default();
    assert_eq!(policy.stop("validation".into()), None);
    assert!(matches!(policy, Policy::Recover));
    let app = crate::App::new(crate::AppSpec::new("default", (30., 30.), || (), |_, _| crate::el()));
    let handle = app.handle();
    assert!(handle.shared.core.gpu_failure.get().is_none());
    let _app = app.terminal_gpu_loss();
    let latch = handle.shared.core.gpu_failure.get().expect("the same handle sees the builder policy");
    latch.record("device lost".into());
    assert_eq!(handle.window_error().as_deref(), Some("device lost"));
}

#[cfg(all(not(target_arch = "wasm32"), feature = "test-gpu-noop"))]
#[test]
fn worker_observes_loss_without_consuming_host_teardown() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let gpu = Gpu::test_noop();
    let latch = Arc::new(Failure::default());
    let mut policy = Policy::Terminal(latch.clone());
    let woke = Arc::new(AtomicBool::new(false));
    let recovering = Arc::new(());
    policy.watch_setup(&gpu, &woke, |wake| wake.store(true, Ordering::SeqCst)).unwrap();
    Policy::Recover.watch_setup(&gpu, &recovering, |_| panic!("recover must retain the existing waker")).unwrap();
    gpu.device.destroy();
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
    assert!(gpu.is_lost());
    assert!(woke.load(Ordering::SeqCst));
    assert!(!Policy::Recover.failed_on(&gpu));
    assert!(policy.failed_on(&gpu));
    let reason = policy.observe(Some(&gpu)).unwrap_err();
    assert!(reason.contains("GPU device was lost"));
    assert_eq!(latch.message(), Some(reason.clone()));
    assert_eq!(policy.stop("late error".into()), Some(reason));
}

#[cfg(all(not(target_arch = "wasm32"), feature = "test-gpu-noop"))]
#[test]
fn a_recovering_window_wakes_only_on_its_devices_loss() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let gpu = Gpu::test_noop();
    let mut renderer = crate::render::Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
    let owner = Arc::new(crate::app::SharedCore::default());
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    owner.connect(Arc::new(move || { count.fetch_add(1, Ordering::Relaxed); }));
    wakes.store(0, Ordering::Relaxed);
    for _ in 0..2 {
        Policy::Recover.bind_device_loss(&gpu, &mut renderer, &owner);
    }
    assert!(Policy::Recover.admits_present(&gpu));
    gpu.failure.record("uncaptured validation error".into());
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    assert!(Policy::Recover.admits_present(&gpu));

    gpu.device.destroy();
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
    assert!(gpu.is_lost());
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(renderer.device_loss.as_ref().unwrap().is_lost());

    let late = Arc::new(crate::app::SharedCore::default());
    Policy::Recover.bind_device_loss(&gpu, &mut renderer, &late);
    assert!(late.take_window().woken);
    assert!(!Policy::Recover.admits_present(&gpu), "a lost device must not submit or present");
}
