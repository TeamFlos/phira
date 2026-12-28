//! Score uploads outlive the results screen. Only the HTTP work runs on a worker;
//! the main loop applies responses in order, including after a retry or a song change.
use super::{check_response, is_current_session, send_raw, Client, Session, User, SESSION, SESSION_UPDATE_LOCK};
use crate::{get_data, get_data_mut, save_data};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use prpr::{
    scene::{RecordUpdateState, UploadFn, UploadResult},
    task::Task,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{mpsc, Arc, Weak},
    time::Duration,
};
use tracing::warn;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Score {
    chart: i32,
    token: String,
    chart_updated: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    id: i32,
    exp_delta: f64,
    new_best: bool,
    improvement: u32,
    new_rks: f32,
}

impl Receipt {
    fn apply(self, player: &mut User) -> RecordUpdateState {
        // A retry can reuse the same GameScene, whose BasicPlayer is a launch-time snapshot.
        let previous = std::mem::replace(&mut player.rks, self.new_rks);
        RecordUpdateState {
            best: self.new_best,
            improvement: self.improvement,
            gain_exp: self.exp_delta as f32,
            new_rks: Some(self.new_rks),
            rks_delta: Some(self.new_rks - previous),
        }
    }
}

struct Job {
    score: Score,
    screen: Option<UploadResult>,
    round: Option<mpsc::Sender<i32>>,
}

#[derive(Default)]
struct Queue {
    session: Weak<Session>,
    player_id: i32,
    active: Option<(Job, Task<Result<Receipt>>)>,
    waiting: VecDeque<Job>,
    failed: VecDeque<Job>,
}

thread_local! {
    static UPLOADS: RefCell<Queue> = RefCell::default();
}

impl Queue {
    fn owns(&self, player_id: i32, session: &Weak<Session>) -> bool {
        self.player_id == player_id && self.session.ptr_eq(session)
    }

    fn next(&mut self) -> Option<Job> {
        // Keep fresh plays (including live multiplayer rounds) ahead of old retries.
        let index = self.waiting.iter().position(|job| job.screen.is_some()).unwrap_or(0);
        let job = self.waiting.remove(index)?;
        // Only a new submission triggers another pass over detached failures.
        // A failed retry must never immediately schedule itself again.
        if job.screen.is_some() {
            while let Some(mut failed) = self.failed.pop_front() {
                // A touch can close the screen in the frame the error arrived. Only
                // an error actually taken by the screen has a manual retry dialog.
                if failed.screen.take().is_none_or(|screen| screen.take().is_some()) {
                    self.waiting.push_back(failed);
                }
            }
        }
        Some(job)
    }

    fn finish(&mut self, mut job: Job, result: Result<Receipt>, player: &mut User) {
        match result {
            Ok(receipt) => {
                if let Some(round) = job.round {
                    let _ = round.send(receipt.id);
                }
                let state = receipt.apply(player);
                if let Some(screen) = job.screen {
                    screen.set(Some(Ok(state)));
                }
            }
            Err(err) => {
                let retry = retryable(&err);
                if let Some(screen) = &job.screen {
                    screen.set(Some(Err(err)));
                }
                // The room must be notified now, never by a retry in another round.
                job.round = None;
                if retry {
                    self.failed.push_back(job);
                } else {
                    warn!(chart = job.score.chart, "background score upload rejected");
                }
            }
        }
    }
}

fn retryable(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        e.is_timeout()
            || e.is_connect()
            || e.is_body()
            || e.is_request()
            || e.status().is_some_and(|s| s.is_server_error() || matches!(s.as_u16(), 408 | 429))
    })
}

pub(crate) fn for_chart(player_id: i32, chart: i32, chart_updated: Option<DateTime<Utc>>, round: Option<mpsc::Sender<i32>>) -> UploadFn {
    let session = SESSION.load_full().as_ref().map(Arc::downgrade).unwrap_or_default();
    Arc::new(move |data| {
        let screen = UploadResult::default();
        if !session.upgrade().is_some_and(|s| is_current_session(&s)) || get_data().me.as_ref().map(|me| me.id) != Some(player_id) {
            screen.set(Some(Err(anyhow!("session changed during play"))));
            return screen;
        }
        UPLOADS.with_borrow_mut(|queue| {
            if !queue.owns(player_id, &session) {
                *queue = Queue {
                    player_id,
                    session: session.clone(),
                    ..Queue::default()
                };
            }
            queue.waiting.push_back(Job {
                score: Score {
                    chart,
                    token: STANDARD.encode(data),
                    chart_updated,
                },
                screen: Some(screen.clone()),
                round: round.clone(),
            });
        });
        screen
    })
}

pub(crate) fn pending(chart: i32) -> bool {
    UPLOADS.with_borrow(|queue| {
        queue.active.as_ref().is_some_and(|(job, _)| job.score.chart == chart) || queue.waiting.iter().any(|job| job.score.chart == chart)
    })
}

pub(crate) fn update() {
    UPLOADS.with_borrow_mut(|queue| {
        if queue.active.is_none() && queue.waiting.is_empty() && queue.failed.is_empty() {
            return;
        }
        // Login and token refresh replace the session and the request credentials together.
        // Skip a busy frame rather than blocking gameplay or mixing two logins.
        let Ok(_guard) = SESSION_UPDATE_LOCK.try_lock() else { return };
        let (Some(session), Some(me)) = (SESSION.load_full(), get_data_mut().me.as_mut()) else {
            *queue = Queue::default();
            return;
        };
        if !queue.owns(me.id, &Arc::downgrade(&session)) {
            *queue = Queue::default();
            return;
        }
        if let Some((job, mut task)) = queue.active.take() {
            let Some(result) = task.take() else {
                queue.active = Some((job, task));
                return;
            };
            let changed = result.as_ref().is_ok_and(|r| r.new_rks != me.rks);
            queue.finish(job, result, me);
            if changed {
                if let Err(err) = save_data() {
                    warn!(?err, "failed to save updated RKS");
                }
            }
        }
        if get_data().config.offline_mode {
            return;
        }
        if let Some(job) = queue.next() {
            // Capture this account's credentials before handing the request to Tokio.
            let request = Client::post("/play/upload", &job.score).timeout(Duration::from_secs(30));
            let task = Task::new(async move {
                let response = send_raw(request).await?;
                let status = response.status();
                if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
                    response.error_for_status_ref()?;
                }
                Ok(check_response(response).await?.json().await?)
            });
            queue.active = Some((job, task));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(chart: i32) -> (Job, UploadResult) {
        let screen = UploadResult::default();
        (
            Job {
                score: Score {
                    chart,
                    token: String::new(),
                    chart_updated: None,
                },
                screen: Some(screen.clone()),
                round: None,
            },
            screen,
        )
    }

    fn receipt(id: i32, new_rks: f32) -> Receipt {
        Receipt {
            id,
            exp_delta: 0.,
            new_best: true,
            improvement: 100,
            new_rks,
        }
    }

    fn http_error(status: u16) -> anyhow::Error {
        let response = http::Response::builder().status(status).body("").unwrap();
        reqwest::Response::from(response).error_for_status().unwrap_err().into()
    }

    #[test]
    fn consecutive_plays_use_the_last_confirmed_rks_even_on_retry() {
        let mut player = User { rks: 12., ..User::default() };
        let first = receipt(1, 12.25).apply(&mut player);
        let second = receipt(2, 12.125).apply(&mut player);
        let third = receipt(3, 12.125).apply(&mut player);
        assert_eq!(first.rks_delta, Some(0.25));
        assert_eq!(second.rks_delta, Some(-0.125));
        assert_eq!(third.rks_delta, Some(0.));
        assert_eq!(player.rks, 12.125);
    }

    #[test]
    fn leaving_results_does_not_lose_the_score_or_the_round() {
        let mut queue = Queue::default();
        let mut player = User::default();
        let (mut first, screen) = job(7);
        let (tx, rx) = mpsc::channel();
        first.round = Some(tx);
        drop(screen);
        queue.finish(first, Ok(receipt(42, 14.5)), &mut player);
        assert_eq!(rx.try_recv().unwrap(), 42);
        let (next, screen) = job(8);
        queue.finish(next, Ok(receipt(43, 14.75)), &mut player);
        let result = screen.take().unwrap().unwrap();
        assert_eq!(result.rks_delta, Some(0.25));
        assert_eq!(result.new_rks, Some(14.75));
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn detached_failure_waits_for_another_submission_and_cannot_report_to_old_room() {
        let mut player = User::default();
        let mut queue = Queue::default();
        let (mut failed, screen) = job(1);
        drop(screen);
        let (tx, rx) = mpsc::channel();
        failed.round = Some(tx);
        queue.finish(failed, Err(http_error(503)), &mut player);
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(queue.next().is_none());
        let (new, _screen) = job(2);
        queue.waiting.push_back(new);
        assert_eq!(queue.next().unwrap().score.chart, 2);
        let retry = queue.next().unwrap();
        assert_eq!(retry.score.chart, 1);
        assert!(retry.round.is_none());
        queue.finish(retry, Err(http_error(429)), &mut player);
        assert!(queue.next().is_none());
        assert_eq!(queue.failed.len(), 1);
    }

    #[test]
    fn manual_retry_and_permanent_errors_are_not_queued_twice() {
        let mut queue = Queue::default();
        let mut player = User::default();
        let (visible, screen) = job(1);
        queue.finish(visible, Err(http_error(500)), &mut player);
        assert!(screen.take().unwrap().is_err());
        let (detached, screen) = job(2);
        drop(screen);
        queue.finish(detached, Err(http_error(400)), &mut player);
        queue.waiting.push_back(job(3).0);
        assert_eq!(queue.next().unwrap().score.chart, 3);
        assert!(queue.next().is_none());
    }

    #[test]
    fn exiting_on_the_failure_frame_keeps_the_unread_error_retryable() {
        let mut queue = Queue::default();
        let (first, screen) = job(1);
        queue.finish(first, Err(http_error(503)), &mut User::default());
        // The input handler ran before the results screen could consume the error.
        drop(screen);
        queue.waiting.push_back(job(2).0);
        assert_eq!(queue.next().unwrap().score.chart, 2);
        queue.waiting.push_back(job(3).0);
        assert_eq!(queue.next().unwrap().score.chart, 3);
        assert_eq!(queue.next().unwrap().score.chart, 1);
        assert!(queue.next().is_none());
    }

    #[test]
    fn queued_scores_are_bound_to_the_login_that_created_them() {
        let login = || Arc::new(Session::new((String::new(), String::new())));
        let original = login();
        let queue = Queue {
            player_id: 1,
            session: Arc::downgrade(&original),
            ..Queue::default()
        };
        assert!(queue.owns(1, &Arc::downgrade(&original)));
        assert!(!queue.owns(2, &Arc::downgrade(&original)));
        assert!(!queue.owns(1, &Arc::downgrade(&login())));
    }
}
