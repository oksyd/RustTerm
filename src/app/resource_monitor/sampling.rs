use super::*;
use rustterm::session::ResourceError;

const VISIBILITY_INTERVAL: Duration = Duration::from_millis(500);
const DISK_INTERVAL: Duration = Duration::from_secs(30);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);

impl ResourceMonitor {
    pub(super) fn start_sampling(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let interests = self.interests.clone();
        let window = self.window_state.clone();
        let mut visibility = window.visibility.subscribe();
        self.task = Some(cx.spawn(async move |this, cx| {
            let visible = || interests.demand() > 0 && window.content_visible();
            let mut collecting = false;
            let mut last_attempt = None::<Instant>;
            let mut last_disk = None::<Instant>;
            let mut failed = false;
            loop {
                if !client.is_connected() {
                    let _ = this.update(cx, |this, cx| {
                        this.set_state(ResourceState::Disconnected, cx);
                    });
                    break;
                }
                if !visible() {
                    if collecting {
                        collecting = false;
                        if this.update(cx, |this, cx| {
                            this.reset_rates();
                            this.set_state(ResourceState::Paused, cx);
                        }).is_err() {
                            break;
                        }
                    }
                    // Minimized windows and unused monitors sleep until an event.
                    tokio::select! {
                        _ = interests.changed(&mut visibility) => {},
                        _ = cx.background_executor().timer(VISIBILITY_INTERVAL), if interests.demand() > 0 && window.visibility.is_visible() => {},
                    }
                    continue;
                }
                if !collecting {
                    collecting = true;
                    last_attempt = None;
                    failed = false;
                    if this.update(cx, |this, cx| {
                        this.reset_rates();
                        this.set_state(ResourceState::Loading, cx);
                    }).is_err() {
                        break;
                    }
                }
                let include_disks = interests.demand() > 1
                    && last_disk.is_none_or(|at| at.elapsed() >= DISK_INTERVAL);
                let interval = if failed { RETRY_INTERVAL } else { SAMPLE_INTERVAL };
                if last_attempt.is_none_or(|at| at.elapsed() >= interval)
                    || (include_disks && !failed && last_disk.is_none())
                {
                    last_attempt = Some(Instant::now());
                    let sample = client.sample(include_disks);
                    futures_util::pin_mut!(sample);
                    let result = loop {
                        tokio::select! {
                            result = &mut sample => break Some(result),
                            _ = interests.changed(&mut visibility) => {
                                if !visible() { break None; }
                            },
                            _ = cx.background_executor().timer(VISIBILITY_INTERVAL) => {
                                if !visible() { break None; }
                                let _ = this.update(cx, |this, cx| {
                                    this.set_state(freshness(this.state, this.sampled_at, Instant::now()), cx);
                                });
                            },
                        }
                    };
                    // Dropping an unfinished sample closes its SSH channel only.
                    let Some(result) = result else { continue; };
                    if matches!(result, Err(ResourceError::Unsupported)) {
                        let _ = this.update(cx, |this, cx| this.set_state(ResourceState::Unsupported, cx));
                        break;
                    }
                    if !visible() { continue; }
                    failed = result.is_err();
                    if result.is_ok() && include_disks {
                        last_disk = Some(Instant::now());
                    }
                    if this.update(cx, |this, cx| {
                        match result {
                            Ok(snapshot) => this.accept(snapshot, cx),
                            Err(error) => {
                                this.reset_rates();
                                this.error = Some(error.to_string());
                                this.set_state(if client.is_connected() { ResourceState::Failed } else { ResourceState::Disconnected }, cx);
                                cx.notify();
                            },
                        }
                    }).is_err() {
                        break;
                    }
                }
                tokio::select! {
                    _ = interests.changed(&mut visibility) => {},
                    _ = cx.background_executor().timer(VISIBILITY_INTERVAL) => {},
                }
            }
        }));
    }
}
