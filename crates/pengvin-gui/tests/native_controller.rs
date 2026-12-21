//! Explicit native-window lifecycle check; never run by the offscreen/default suite.
use pengvin_gui::{
    AppWindow,
    controller::ControllerWorker,
    slint::{self, ComponentHandle},
};
use std::{
    cell::RefCell,
    future::Future,
    rc::Rc,
    task::{Context, Poll, Waker},
    time::Duration,
};

#[test]
#[ignore = "kernel: requires an X11 display and discovers host controller devices"]
fn controller_startup_waits_for_the_native_window_and_joins_on_exit() {
    use slint::winit_030::winit::platform::x11::EventLoopBuilderExtX11;
    let mut builder = slint::winit_030::winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
    builder.with_x11().with_any_thread(true);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_event_loop_builder(builder)
        .select()
        .unwrap();
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    let window = ui.clone_strong();
    let mut startup = Box::pin(async move { ControllerWorker::start(&window).await });
    // This is the real startup entry point at the point the launcher used to call it.
    // `show()` must neither reject startup nor open devices before the native window exists.
    assert!(matches!(
        startup
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    let running = Rc::new(RefCell::new(None));
    let started = running.clone();
    let task = slint::spawn_local(async move {
        *started.borrow_mut() = Some(
            startup
                .await
                .expect("controller worker starts once the window exists"),
        );
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    // Bound a missing-wakeup regression without sleeping or skipping it.
    let deadline = slint::Timer::default();
    deadline.start(slint::TimerMode::SingleShot, Duration::from_secs(4), || {
        slint::quit_event_loop().unwrap();
    });
    slint::run_event_loop_until_quit().unwrap();
    task.abort();
    let worker = running
        .borrow_mut()
        .take()
        .expect("startup completed before the deadline");
    drop(worker); // Stop and join before the native window is destroyed.
}
