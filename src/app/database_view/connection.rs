use super::*;
use crate::app::interaction::PromptPermit;
use crate::app::ui::prompt::{SshHostContext, confirm_ssh_host};
use rustterm::i18n::messages as i18n_key;
use rustterm::session::HostKeyChallenge;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

impl DatabaseView {
    pub(super) fn connect(
        &mut self,
        secret: Secret,
        ssh: Option<SshOptions>,
        cx: &mut Context<Self>,
    ) {
        let config = self.config.clone();
        self.busy = Some(if self.engine() == SqlEngine::Sqlite {
            i18n_key::DATABASE_OPENING_DATABASE
        } else {
            i18n_key::COMMON_CONNECTING_PROGRESS
        });
        let generation = self.generation;
        let tunnel = ssh.map(|ssh| (ssh, self.trust_channel(cx)));
        let task =
            cx.background_executor()
                .spawn(rustterm::connection_progress::Progress::connecting(
                    DatabaseClient::connect(config, secret, tunnel),
                ));
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || generation != this.generation {
                    if let Ok(client) = result {
                        client.close();
                    }
                    return;
                }
                this.trust_task = None;
                this.busy = None;
                match result {
                    Ok(client) => {
                        let observed = client.clone();
                        this.watch_task = Some(cx.spawn(async move |this, cx| {
                            observed.closed().await;
                            let _ = this.update(cx, |this, cx| {
                                if this.closed || this.generation != generation {
                                    return;
                                }
                                this.state = State::Disconnected;
                                this.close_monitor();
                                cx.emit(PaneEvent::Activity);
                                cx.notify();
                            });
                        }));
                        this.client = Some(client);
                        this.state = State::Connected;
                        this.load_browser(cx);
                        if this.page == WorkspacePage::Sessions {
                            this.start_monitor_poll(cx);
                            this.refresh_sessions(cx);
                        }
                    }
                    Err(error) => {
                        this.state = State::Failed;
                        this.fail(error, cx);
                    }
                }
                cx.emit(PaneEvent::connection_result(this.state == State::Connected));
                cx.notify();
            });
        }));
    }

    fn trust_channel(&mut self, cx: &mut Context<Self>) -> mpsc::Sender<HostKeyChallenge> {
        let (sender, mut receiver) = mpsc::channel::<HostKeyChallenge>(1);
        let generation = self.generation;
        let prompts = self.window_state.prompts.clone();
        self.trust_task = Some(cx.spawn(async move |this, cx| {
            while let Some(challenge) = receiver.recv().await {
                loop {
                    if challenge.reply.is_closed() {
                        return;
                    }
                    let current = this
                        .update(cx, |this, cx| {
                            if !this.awaiting_host_key(generation) {
                                return None;
                            }
                            if this.state != State::WaitingHostKey {
                                this.state = State::WaitingHostKey;
                                this.busy = Some(i18n_key::TERMINAL_WAITING_FOR_HOST_CONFIRMATION);
                                cx.emit(PaneEvent::Activity);
                                cx.notify();
                            }
                            Some((
                                this.window_state.handle,
                                this.visible && this.window_state.content_visible(),
                            ))
                        })
                        .ok()
                        .flatten();
                    match current {
                        Some((host, true)) => {
                            if let Some(permit) = prompts.acquire() {
                                let done = host
                                    .update(cx, |_, window, cx| {
                                        this.update(cx, |this, cx| {
                                            this.prompt_host_key(
                                                challenge, permit, generation, window, cx,
                                            )
                                        })
                                    })
                                    .ok()
                                    .and_then(Result::ok)
                                    .flatten();
                                if let Some(done) = done {
                                    let _ = done.await;
                                }
                                break;
                            }
                        }
                        Some((_, false)) => {}
                        None => return,
                    }
                    // Only wait while an actual SSH handshake needs the exclusive
                    // window prompt. Dropping this task cancels this wait immediately.
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
            }
        }));
        sender
    }

    fn awaiting_host_key(&self, generation: usize) -> bool {
        !self.closed
            && self.generation == generation
            && matches!(self.state, State::Connecting | State::WaitingHostKey)
    }

    fn prompt_host_key(
        &mut self,
        challenge: HostKeyChallenge,
        permit: PromptPermit,
        generation: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<()>> {
        if !self.awaiting_host_key(generation)
            || self.window_state.is_locked()
            || challenge.reply.is_closed()
            || !permit.is_valid()
        {
            return None;
        }
        let config = match &self.config {
            DatabaseConfig::Mysql(config)
            | DatabaseConfig::Postgres(config)
            | DatabaseConfig::ClickHouse(config) => config,
            DatabaseConfig::Sqlite(_) => return None,
        };
        let (finished, done) = oneshot::channel();
        self.native_pending = true;
        let response = confirm_ssh_host(
            &challenge,
            SshHostContext::Database(&config.host, config.port),
            window,
            cx,
        );
        // GPUI's native prompt has no programmatic dismiss API. Keep its permit
        // alive until the dialog is answered, even if this pane is cancelled.
        // The generation check below prevents a late answer from trusting a new
        // or already cancelled connection.
        cx.spawn_in(window, async move |this, cx| {
            let trusted = response.await;
            let current = this
                .update(cx, |this, cx| {
                    this.native_pending = false;
                    let current = this.awaiting_host_key(generation) && permit.is_valid();
                    if current {
                        this.state = State::Connecting;
                        this.busy = Some(i18n_key::COMMON_CONNECTING_PROGRESS);
                        cx.emit(PaneEvent::Activity);
                    }
                    cx.notify();
                    current
                })
                .unwrap_or(false);
            let _ = challenge.reply.send(trusted && current);
            drop(permit);
            let _ = finished.send(());
        })
        .detach();
        cx.notify();
        Some(done)
    }
}
