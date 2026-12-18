use crate::*;

pub(crate) fn spawn_snapshot_updates<T>(
    cx: &mut Context<'_, T>,
    supervisor: Supervisor,
    subscription: SnapshotSubscription,
    mut update: impl FnMut(&mut T, &std::sync::Arc<Snapshot>, &mut Context<'_, T>) + 'static,
) -> Task<()>
where
    T: 'static,
{
    cx.spawn(async move |this, cx| {
        let capture_consumer =
            std::any::TypeId::of::<T>() == std::any::TypeId::of::<crate::CaptureWindow>();
        while subscription.changed().await {
            let snapshot = supervisor.snapshot_shared();
            let result = if capture_consumer {
                super::model::store_capture_snapshot(&supervisor, std::sync::Arc::clone(&snapshot));
                this.update(cx, |view, cx| update(view, &snapshot, cx))
            } else {
                this.update(cx, |view, cx| update(view, &snapshot, cx))
            };
            if let Err(error) = result {
                if capture_consumer {
                    super::model::forget_capture_snapshot(&supervisor);
                }
                super::model::report_detached_ui_update("snapshot update", error);
                break;
            }
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
        }
    })
}

#[cfg(test)]
pub(crate) async fn wait_for_supervisor_terminal(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
) -> bool {
    loop {
        if !supervisor_is_active(supervisor) {
            return true;
        }
        if !subscription.changed().await {
            return !supervisor_is_active(supervisor);
        }
    }
}

#[cfg(test)]
pub(crate) async fn wait_for_owned_jobs_with_deadline(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &native_event_job::NativeEventJobManager,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> bool {
    let mut job_subscription = jobs.subscribe();
    wait_for_owned_jobs_with_subscription(
        supervisor,
        subscription,
        jobs,
        &mut job_subscription,
        executor,
        timeout,
    )
    .await
}

pub(crate) async fn wait_for_owned_jobs_with_subscription(
    supervisor: &Supervisor,
    subscription: &SnapshotSubscription,
    jobs: &native_event_job::NativeEventJobManager,
    job_subscription: &mut native_event_job::NativeEventJobSubscription,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> bool {
    let mut timer = Box::pin(executor.timer(timeout));
    let mut capture_open = true;
    let mut job_open = true;
    loop {
        if !supervisor_is_active(supervisor) && !jobs.snapshot().status.is_active() {
            return true;
        }
        if !capture_open && !job_open {
            return false;
        }
        let mut capture_changed = capture_open.then(|| Box::pin(subscription.changed()));
        let mut job_changed = job_open.then(|| Box::pin(job_subscription.changed()));
        enum WaitOutcome {
            TimedOut,
            Capture(bool),
            Job(bool),
        }
        let outcome = poll_fn(|cx| {
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitOutcome::TimedOut);
            }
            if let Some(future) = capture_changed.as_mut()
                && let Poll::Ready(changed) = future.as_mut().poll(cx)
            {
                return Poll::Ready(WaitOutcome::Capture(changed));
            }
            if let Some(future) = job_changed.as_mut()
                && let Poll::Ready(changed) = future.as_mut().poll(cx)
            {
                return Poll::Ready(WaitOutcome::Job(changed));
            }
            Poll::Pending
        })
        .await;
        match outcome {
            WaitOutcome::TimedOut => {
                return !supervisor_is_active(supervisor) && !jobs.snapshot().status.is_active();
            }
            WaitOutcome::Capture(false) => capture_open = false,
            WaitOutcome::Job(false) => job_open = false,
            WaitOutcome::Capture(true) | WaitOutcome::Job(true) => {}
        }
    }
}
