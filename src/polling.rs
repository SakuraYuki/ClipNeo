// macOS exposes a pasteboard change count. Keep network delivery independent of this timer.
use crate::Command;
use async_channel::Sender;
use block2::RcBlock;
use clipneo::platform;
use core_graphics::event_source::CGEventSourceStateID;
use gpui::BackgroundExecutor;
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_foundation::{
    NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNumber, NSString, ns_string,
};
use std::{
    ptr::NonNull,
    time::{Duration, Instant},
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: CGEventSourceStateID, event: u32) -> f64;
    fn CGSessionCopyCurrentDictionary() -> *mut NSDictionary<NSString, AnyObject>;
}

fn idle_seconds() -> f64 {
    // kCGAnyInputEventType returns elapsed time only. No event tap or keystroke access.
    unsafe {
        CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::CombinedSessionState, u32::MAX)
    }
}

fn screen_locked() -> bool {
    // The Copy function returns an owned, toll-free bridged CFDictionary.
    let session = unsafe { Retained::from_raw(CGSessionCopyCurrentDictionary()) };
    session
        .and_then(|s| s.objectForKey(ns_string!("CGSSessionScreenIsLocked")))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .is_some_and(|v| v.boolValue())
}

fn interval(since_copy: Duration, idle: f64) -> Duration {
    Duration::from_millis(if since_copy < Duration::from_secs(4) {
        40
    } else if idle >= 60. {
        1000
    } else if since_copy >= Duration::from_secs(30) && idle >= 2. {
        500
    } else {
        150
    })
}

pub(super) async fn run(executor: &BackgroundExecutor, poll: Sender<Command>) {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let (tx, changes) = async_channel::bounded(1);
    let observers = [
        (ns_string!("com.apple.screenIsLocked"), true),
        (ns_string!("com.apple.screenIsUnlocked"), false),
    ]
    .map(|(name, locked)| {
        let tx = tx.clone();
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = tx.force_send(locked);
        });
        // The center copies the block. Only the channel crosses threads.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &callback)
        }
    });
    let mut locked = screen_locked();
    let mut last = platform::revision();
    let mut changed: Option<Instant> = None;
    let mut heartbeat = Instant::now();
    loop {
        let delay = if locked {
            // Recover from a missed unlock after sleep without polling the pasteboard.
            Duration::from_secs(15)
        } else {
            interval(
                changed.map_or(Duration::MAX, |t| t.elapsed()),
                idle_seconds(),
            )
        };
        tokio::select! {
            biased;
            Ok(state) = changes.recv() => locked = state,
            _ = executor.timer(delay) => {
                if locked { locked = screen_locked(); }
            }
        }
        if locked {
            continue;
        }
        let now = Instant::now();
        let revision = platform::revision();
        if revision != last {
            last = revision;
            changed = Some(now);
        } else if now < heartbeat {
            continue;
        }
        heartbeat = now + Duration::from_secs(15);
        if poll.try_send(Command::Poll).is_err() {
            break;
        }
    }
    for observer in observers {
        unsafe {
            center.removeObserver(observer.as_ref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_copies_take_priority_and_input_restores_responsiveness() {
        for (age, idle, ms) in [
            (3, 90., 40),
            (4, 0., 150),
            (29, 10., 150),
            (30, 2., 500),
            (90, 60., 1000),
            (91, 0.1, 150),
            (0, 0., 40),
        ] {
            assert_eq!(
                interval(Duration::from_secs(age), idle),
                Duration::from_millis(ms)
            );
        }
    }
}
