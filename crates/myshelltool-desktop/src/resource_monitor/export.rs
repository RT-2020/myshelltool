use gpui_kit::{App, Context, Window};
use serde_json::{Value, json};

use super::{Capacity, Reading, ResourceMonitor, epoch_millis, percentage};
use crate::files::write_local_snapshot;

impl ResourceMonitor {
    pub(super) fn export(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.export_in_progress || self.history.last().is_none() {
            return;
        }
        let Some(exported_at) = epoch_millis().and_then(iso_utc) else {
            self.export_notice = Some(("本机时间不可用，未导出资源历史。".into(), true));
            cx.notify();
            return;
        };
        let session = self.session_label.clone();
        let history = self.history.samples.clone();
        let capacity = self
            .capacity
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .cloned();
        let runtime = self.runtime.clone();
        let base = std::env::current_dir();
        let Ok(base) = base else {
            self.export_notice = Some(("无法打开导出位置。".into(), true));
            cx.notify();
            return;
        };
        self.export_in_progress = true;
        self.export_notice = None;
        let path = App::prompt_for_new_path(cx, &base, Some("myshelltool-resource-history.json"));
        cx.spawn(async move |monitor, cx| {
            let result = match path.await {
                Ok(Ok(Some(path))) => runtime
                    .spawn(async move {
                        let payload = envelope(
                            &exported_at,
                            session.as_deref(),
                            history.iter(),
                            capacity.as_ref(),
                        );
                        let bytes = serde_json::to_vec_pretty(&payload)
                            .map_err(|_| "无法编码资源历史。".to_owned())?;
                        write_local_snapshot(&path, bytes, None)
                            .await
                            .map_err(|error| error.to_string())?;
                        Ok::<_, String>(Some("资源历史已导出。".to_owned()))
                    })
                    .await
                    .unwrap_or_else(|_| Err("资源历史导出任务中断。".into())),
                Ok(Ok(None)) => Ok(None),
                _ => Err("无法打开本机保存窗口。".into()),
            };
            let _ = monitor.update(cx, |monitor, cx| {
                monitor.export_in_progress = false;
                monitor.export_notice = match result {
                    Ok(message) => message.map(|message| (message, false)),
                    Err(error) => Some((error, true)),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn envelope<'a>(
    exported_at: &str,
    session: Option<&str>,
    history: impl Iterator<Item = &'a Reading>,
    capacity: Option<&Capacity>,
) -> Value {
    let mut history: Vec<Value> = history.map(|reading| snapshot(session, reading)).collect();
    if let Some((last, capacity)) = history.last_mut().zip(capacity) {
        // Capacity is sampled separately on the current filesystem. Its own
        // sampledAt is preserved without assigning that value to older times.
        last["diskTotal"] = json!(capacity.total);
        last["diskUsed"] = json!(capacity.used);
        last["disks"] =
            json!([{ "mount": capacity.path, "total": capacity.total, "used": capacity.used }]);
        last["filesystemCapacity"] = json!({
            "directory": capacity.path, "availableBytes": capacity.available, "sampledAt": capacity.timestamp,
            "scope":"current-sftp-directory-filesystem",
        });
    }
    json!({ "exportedAt": exported_at, "sessionId": session, "snapshot": history.last(), "history": history })
}

fn snapshot(session: Option<&str>, reading: &Reading) -> Value {
    let sample = reading.sample;
    json!({
        "sessionId": session, "timestamp": reading.timestamp, "cpuUsage": percentage(sample.cpu_usage),
        "cpuCores": sample.cpu_cores, "memTotal": sample.mem_total, "memUsed": sample.mem_used,
        "netRxBytes": sample.net_rx_bytes, "netTxBytes": sample.net_tx_bytes,
        "diskReadBytes": sample.disk_read_bytes, "diskWriteBytes": sample.disk_write_bytes,
        "netRxBytesPerSec": sample.net_rx_bytes_per_sec, "netTxBytesPerSec": sample.net_tx_bytes_per_sec,
        "diskReadBytesPerSec": sample.disk_read_bytes_per_sec, "diskWriteBytesPerSec": sample.disk_write_bytes_per_sec,
    })
}

pub(super) fn clock_label(millis: u64) -> String {
    let secs = millis / 1000;
    format!(
        "{:02}:{:02}:{:02}.{:03} UTC",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60,
        millis % 1000
    )
}

/// Convert an epoch timestamp to a bounded UTC RFC 3339 timestamp.
fn iso_utc(millis: u64) -> Option<String> {
    let seconds = millis / 1000;
    let mut days = seconds / 86_400;
    let mut year = 1970u64;
    let leap = |year: u64| {
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
    };
    loop {
        let length = 365 + u64::from(leap(year));
        if days < length {
            break;
        }
        year += 1;
        days -= length;
        if year > 9999 {
            return None;
        }
    }
    let mut month = 1;
    for length in [
        31,
        28 + u64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if days < length {
            break;
        }
        month += 1;
        days -= length;
    }
    Some(format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        days + 1,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        millis % 1000
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_monitor::tests::reading;

    #[test]
    fn utc_works_at_epoch_and_leap_transition() {
        assert_eq!(iso_utc(0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            iso_utc(1_709_164_800_123).as_deref(),
            Some("2024-02-29T00:00:00.123Z")
        );
    }

    #[test]
    fn export_preserves_legacy_envelope_and_distinguishes_missing_and_zero() {
        let samples = [reading(None, 8, 3), reading(Some(0.), 8, 0)];
        let result = envelope(
            "1970-01-01T00:00:00.000Z",
            Some("synthetic"),
            samples.iter(),
            None,
        );
        assert_eq!(result["sessionId"], "synthetic");
        assert!(result["history"][0]["cpuUsage"].is_null());
        assert_eq!(result["history"][1], result["snapshot"]);
        assert_eq!(result["snapshot"]["cpuUsage"].as_f64(), Some(0.));
    }
}
