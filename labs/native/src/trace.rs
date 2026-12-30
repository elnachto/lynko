use slint::winit_030::{winit, CustomApplicationHandler, EventResult};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

type Counts = Arc<Mutex<BTreeMap<String, u64>>>;

pub struct Trace {
    counts: Counts,
}

impl Trace {
    pub fn start() -> Self {
        let counts = Counts::default();
        let shared = counts.clone();
        std::thread::spawn(move || loop {
            let line = shared
                .lock()
                .unwrap()
                .iter()
                .map(|(name, count)| format!(" {name}:{count}"))
                .collect::<String>();
            lab_shared::report(&format!("trace{line}"));
            std::thread::sleep(Duration::from_secs(1));
        });
        Self { counts }
    }

    fn count(&self, group: &str, event: &dyn std::fmt::Debug) -> EventResult {
        let text = format!("{event:?}");
        let name = text
            .split(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or_default();
        *self
            .counts
            .lock()
            .unwrap()
            .entry(format!("{group}.{name}"))
            .or_default() += 1;
        EventResult::Propagate
    }
}

impl CustomApplicationHandler for Trace {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) -> EventResult {
        self.count("wake", &cause)
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _id: WindowId,
        _window: Option<&Window>,
        _slint_window: Option<&slint::Window>,
        event: &WindowEvent,
    ) -> EventResult {
        self.count("window", event)
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _id: DeviceId,
        event: DeviceEvent,
    ) -> EventResult {
        self.count("device", &event)
    }
}
