#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("configuration updater has exited")]
    Exited,
    #[error("configuration updater failed")]
    Failed,
}

enum State<Configuration> {
    Running {
        applied: Configuration,
        applied_epoch: u64,
        requested_epoch: u64,
        pending: Option<(u64, Configuration)>,
    },
    Stopped {
        applied: Configuration,
        applied_epoch: u64,
    },
    Failed {
        applied: Configuration,
    },
}

impl<Configuration> State<Configuration> {
    fn applied(&self) -> &Configuration {
        match self {
            Self::Running { applied, .. }
            | Self::Stopped { applied, .. }
            | Self::Failed { applied } => applied,
        }
    }
}

pub struct Updater<Configuration> {
    flagged_configuration_and_condition:
        std::sync::Arc<(std::sync::Mutex<State<Configuration>>, std::sync::Condvar)>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread_panicked: std::sync::atomic::AtomicBool,
}

impl<Configuration: Clone + Send + 'static> Updater<Configuration> {
    pub fn new<ContextType, Update>(
        initial_configuration: Configuration,
        context: ContextType,
        update: Update,
    ) -> Self
    where
        ContextType: Send + 'static,
        Update: Fn(ContextType, &Configuration, &Configuration) -> ContextType + Send + 'static,
    {
        Self::spawn(
            initial_configuration,
            context,
            move |context, previous_configuration, configuration| {
                Some(update(context, previous_configuration, configuration))
            },
        )
    }

    pub fn new_fallible<ContextType, UpdateFailure, Update>(
        initial_configuration: Configuration,
        context: ContextType,
        update: Update,
    ) -> Self
    where
        ContextType: Send + 'static,
        Update: Fn(ContextType, &Configuration, &Configuration) -> Result<ContextType, UpdateFailure>
            + Send
            + 'static,
    {
        Self::spawn(
            initial_configuration,
            context,
            move |context, previous_configuration, configuration| {
                update(context, previous_configuration, configuration).ok()
            },
        )
    }

    fn spawn<ContextType, Update>(
        initial_configuration: Configuration,
        context: ContextType,
        update: Update,
    ) -> Self
    where
        ContextType: Send + 'static,
        Update:
            Fn(ContextType, &Configuration, &Configuration) -> Option<ContextType> + Send + 'static,
    {
        let previous_configuration = initial_configuration.clone();
        let flagged_configuration_and_condition = std::sync::Arc::new((
            std::sync::Mutex::new(State::Running {
                applied: initial_configuration,
                applied_epoch: 0,
                requested_epoch: 0,
                pending: None,
            }),
            std::sync::Condvar::new(),
        ));
        let thread_flagged_configuration_and_condition =
            flagged_configuration_and_condition.clone();
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let thread_running = running.clone();
        Self {
            flagged_configuration_and_condition,
            thread: std::sync::Mutex::new(Some(std::thread::spawn(move || {
                let mut context = context;
                let mut previous_configuration = previous_configuration;
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    while thread_running.load(std::sync::atomic::Ordering::Acquire) {
                        let pending = {
                            let (lock, condvar) = &*thread_flagged_configuration_and_condition;
                            let mut state = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            loop {
                                if !thread_running.load(std::sync::atomic::Ordering::Acquire) {
                                    break None;
                                }
                                match &mut *state {
                                    State::Running { pending, .. } => {
                                        if let Some(pending) = pending.take() {
                                            break Some(pending);
                                        }
                                    }
                                    State::Stopped { .. } | State::Failed { .. } => break None,
                                }
                                let next = condvar
                                    .wait(state)
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                state = next;
                            }
                        };
                        let Some((target_epoch, configuration)) = pending else {
                            break;
                        };
                        let Some(next_context) =
                            update(context, &previous_configuration, &configuration)
                        else {
                            let (lock, condvar) = &*thread_flagged_configuration_and_condition;
                            let mut state = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let applied = state.applied().clone();
                            *state = State::Failed { applied };
                            condvar.notify_all();
                            return;
                        };
                        context = next_context;
                        previous_configuration = configuration.clone();
                        let (lock, condvar) = &*thread_flagged_configuration_and_condition;
                        let mut state = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let State::Running {
                            applied,
                            applied_epoch,
                            ..
                        } = &mut *state
                        {
                            if target_epoch > *applied_epoch {
                                *applied = configuration;
                                *applied_epoch = target_epoch;
                            }
                            condvar.notify_all();
                        }
                    }
                }));
                let (lock, condvar) = &*thread_flagged_configuration_and_condition;
                let mut state = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if outcome.is_err() {
                    let applied = state.applied().clone();
                    *state = State::Failed { applied };
                } else if let State::Running {
                    applied,
                    applied_epoch,
                    ..
                } = &*state
                {
                    let applied = applied.clone();
                    let applied_epoch = *applied_epoch;
                    *state = State::Stopped {
                        applied,
                        applied_epoch,
                    };
                }
                condvar.notify_all();
            }))),
            running,
            thread_panicked: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn update(&self, configuration: Configuration) -> Result<(), UpdateError> {
        if self
            .thread_panicked
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(UpdateError::Failed);
        }
        let (lock, condvar) = &*self.flagged_configuration_and_condition;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_epoch = match &mut *state {
            State::Running {
                requested_epoch,
                pending,
                ..
            } => {
                *requested_epoch = requested_epoch.saturating_add(1);
                let epoch = *requested_epoch;
                *pending = Some((epoch, configuration));
                epoch
            }
            State::Failed { .. } => return Err(UpdateError::Failed),
            State::Stopped { .. } => return Err(UpdateError::Exited),
        };
        condvar.notify_all();
        loop {
            if self
                .thread_panicked
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(UpdateError::Failed);
            }
            match &*state {
                State::Running { applied_epoch, .. } if *applied_epoch >= target_epoch => {
                    return Ok(());
                }
                State::Running { .. } => {
                    state = condvar
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                State::Failed { .. } => return Err(UpdateError::Failed),
                State::Stopped { applied_epoch, .. } if *applied_epoch >= target_epoch => {
                    return Ok(());
                }
                State::Stopped { .. } => return Err(UpdateError::Exited),
            }
        }
    }

    pub fn current_configuration(&self) -> Configuration {
        self.flagged_configuration_and_condition
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .applied()
            .clone()
    }

    pub fn updater_failed(&self) -> bool {
        if self
            .thread_panicked
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }
        let state = self
            .flagged_configuration_and_condition
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(&*state, State::Failed { .. })
    }
}

impl<Configuration> Updater<Configuration> {
    pub fn stop(&self) {
        {
            let (lock, condvar) = &*self.flagged_configuration_and_condition;
            let _state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self
                .running
                .swap(false, std::sync::atomic::Ordering::Release)
            {
                condvar.notify_all();
            }
        }
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(thread) = thread {
            let panicked = thread.join().is_err();
            if panicked {
                self.thread_panicked
                    .store(true, std::sync::atomic::Ordering::Release);
                let (_, condvar) = &*self.flagged_configuration_and_condition;
                condvar.notify_all();
            }
        }
    }
}

impl<Configuration> Drop for Updater<Configuration> {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Condvar, Mutex,
    };
    use std::time::Duration;

    #[test]
    fn update_waits_for_application_and_preserves_applied_configuration() {
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let applied = Arc::new(AtomicU64::new(0));
        let updater = Updater::new(
            0_u64,
            (started_sender, release_receiver, Arc::clone(&applied)),
            |(started, release, applied), previous, next| {
                started.send((*previous, *next)).unwrap();
                release.recv_timeout(Duration::from_secs(2)).unwrap();
                applied.store(*next, Ordering::SeqCst);
                (started, release, applied)
            },
        );
        let (returned_sender, returned_receiver) = mpsc::channel();
        std::thread::scope(|scope| {
            let updater_ref = &updater;
            scope.spawn(move || {
                returned_sender.send(updater_ref.update(7)).unwrap();
            });
            assert_eq!(
                started_receiver
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap(),
                (0, 7)
            );
            assert_eq!(updater.current_configuration(), 0);
            assert!(returned_receiver
                .recv_timeout(Duration::from_millis(50))
                .is_err());
            release_sender.send(()).unwrap();
            assert_eq!(
                returned_receiver
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap(),
                Ok(())
            );
            assert_eq!(updater.current_configuration(), 7);
            assert_eq!(applied.load(Ordering::SeqCst), 7);
            assert!(!updater.updater_failed());
        });
    }

    #[test]
    fn update_returns_failed_and_latches_after_panic() {
        let calls = Arc::new(AtomicU64::new(0));
        let closure_calls = Arc::clone(&calls);
        let updater = Updater::new(0_u64, (), move |context, _previous, next| {
            closure_calls.fetch_add(1, Ordering::SeqCst);
            if *next == 7 {
                panic!("updater closure panic");
            }
            context
        });
        assert_eq!(updater.update(7), Err(UpdateError::Failed));
        assert!(updater.updater_failed());
        assert_eq!(updater.current_configuration(), 0);
        assert_eq!(updater.update(8), Err(UpdateError::Failed));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn update_returns_failed_after_closure_error_and_keeps_last_applied_configuration() {
        let updater = Updater::new_fallible(0_u64, (), |context, previous, next| {
            if *next == 7 {
                Ok(context)
            } else {
                Err((*previous, *next))
            }
        });
        assert_eq!(updater.update(7), Ok(()));
        assert_eq!(updater.current_configuration(), 7);
        assert_eq!(updater.update(8), Err(UpdateError::Failed));
        assert!(updater.updater_failed());
        assert_eq!(updater.current_configuration(), 7);
        assert_eq!(updater.update(9), Err(UpdateError::Failed));
    }

    #[test]
    fn update_returns_exited_after_stop() {
        let updater = Updater::new(3_u64, (), |context, _previous, _next| context);
        updater.stop();
        assert_eq!(updater.update(4), Err(UpdateError::Exited));
        assert_eq!(updater.current_configuration(), 3);
        assert!(!updater.updater_failed());
    }

    #[test]
    fn stop_waits_for_in_flight_application() {
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let finished = Arc::new((Mutex::new(false), Condvar::new()));
        let closure_finished = Arc::clone(&finished);
        let updater = Updater::new_fallible(0_u64, (), move |context, _previous, _next| {
            started_sender.send(()).unwrap();
            release_receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let (lock, condvar) = &*closure_finished;
            *lock.lock().unwrap() = true;
            condvar.notify_all();
            Ok::<_, ()>(context)
        });
        let (stopped_sender, stopped_receiver) = mpsc::channel();
        std::thread::scope(|scope| {
            let updater_ref = &updater;
            scope.spawn(move || {
                updater_ref
                    .update(7)
                    .expect("update remains pending until the in-flight application completes");
            });
            started_receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            scope.spawn(move || {
                updater_ref.stop();
                stopped_sender.send(()).unwrap();
            });
            assert!(matches!(
                stopped_receiver.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            release_sender.send(()).unwrap();
            stopped_receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let (lock, condvar) = &*finished;
            let finished = condvar
                .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(2), |finished| {
                    !*finished
                })
                .unwrap();
            assert!(*finished.0);
        });
    }
}
