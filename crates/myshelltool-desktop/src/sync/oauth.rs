use std::time::{Duration, Instant};

use myshelltool_core::oauth_flow::{self, PollVerdict, TransportFault};
use serde::Deserialize;
use zeroize::Zeroizing;

use super::{Backend, GitHub, SyncService, github};

const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const VERIFICATION_URL: &str = "https://github.com/login/device";
const DEFAULT_CLIENT_ID: &str = "Ov23liv57OhgF7Md2kw4";
const BODY_LIMIT: usize = 32 * 1024;

pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: &'static str,
    pub expires_at: Instant,
    pub interval: Duration,
    next_poll: Instant,
    device_code: Zeroizing<String>,
    authorization: String,
}

pub enum DevicePoll {
    Pending,
    Retry(String),
    LoggedIn,
    Ended(String),
}

#[derive(Deserialize)]
struct DeviceResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    interval: Option<u64>,
    scope: Option<String>,
}

impl SyncService {
    pub async fn begin_device_login(&self) -> Result<DeviceCode, String> {
        if !self.backend.device_flow_available() {
            return Err("当前隔离会话不能访问 GitHub 设备授权。".into());
        }
        let authorization = self.data.authorization_fingerprint()?;
        let response = github::client()?
            .post(DEVICE_CODE_URL)
            .header("Accept", "application/json")
            .form(&[("client_id", client_id()), ("scope", "gist")])
            .send()
            .await
            .map_err(|_| "无法向 GitHub 获取设备码。请检查网络后重试。")?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub 设备授权接口返回 HTTP {}。",
                response.status().as_u16()
            ));
        }
        let body = Zeroizing::new(github::bounded_body(response, BODY_LIMIT).await?);
        let data: DeviceResponse =
            serde_json::from_slice(&body).map_err(|_| "GitHub 返回的设备码数据无效。")?;
        let now = Instant::now();
        if data.verification_uri != VERIFICATION_URL
            || !valid_user_code(&data.user_code)
            || data.device_code.is_empty()
            || data.device_code.len() > 512
            || !(1..=1800).contains(&data.expires_in)
        {
            return Err("GitHub 返回的设备授权身份或有效期无效。".into());
        }
        let interval = Duration::from_secs(data.interval.unwrap_or(5).clamp(5, 120));
        Ok(DeviceCode {
            user_code: data.user_code,
            verification_uri: VERIFICATION_URL,
            expires_at: now + Duration::from_secs(data.expires_in),
            interval,
            next_poll: now + interval,
            device_code: Zeroizing::new(data.device_code),
            authorization,
        })
    }

    pub async fn poll_device_login(&self, code: &mut DeviceCode) -> Result<DevicePoll, String> {
        if !self.backend.device_flow_available() {
            return Err("当前隔离会话不能访问 GitHub 设备授权。".into());
        }
        let now = Instant::now();
        if now >= code.expires_at {
            return Ok(DevicePoll::Ended("设备码已过期，请重新登录。".into()));
        }
        if now < code.next_poll {
            return Ok(DevicePoll::Pending);
        }
        code.next_poll = now + code.interval;
        let result = github::client()?
            .post(TOKEN_URL)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", client_id()),
                ("device_code", code.device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await;
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                let fault = if error.is_timeout() {
                    TransportFault::Timeout
                } else if error.is_connect() {
                    TransportFault::Connect
                } else {
                    TransportFault::Other
                };
                return Ok(map_verdict(
                    oauth_flow::verdict_for_transport_fault(fault),
                    code,
                    None,
                ));
            }
        };
        let status = response.status();
        if !status.is_success() {
            return Ok(map_verdict(
                oauth_flow::verdict_for_http_status(status.as_u16()),
                code,
                None,
            ));
        }
        let body = match github::bounded_body(response, BODY_LIMIT).await {
            Ok(body) => Zeroizing::new(body),
            Err(_) => {
                return Ok(map_verdict(
                    oauth_flow::verdict_for_transport_fault(TransportFault::Body),
                    code,
                    None,
                ));
            }
        };
        let data: TokenResponse = match serde_json::from_slice(&body) {
            Ok(data) => data,
            Err(_) => {
                return Ok(map_verdict(
                    oauth_flow::verdict_for_unparsable_body(status.as_u16()),
                    code,
                    None,
                ));
            }
        };
        let token = data.access_token.map(Zeroizing::new);
        // The service-supplied error text is never shown; it could contain secrets.
        let verdict = oauth_flow::verdict_for_token_body(
            token.as_ref().map(|token| token.as_str()),
            data.error.as_deref(),
        );
        if verdict != PollVerdict::Success {
            return Ok(map_verdict(verdict, code, data.interval));
        }
        let token = token.ok_or("GitHub 没有返回令牌。")?;
        if !data
            .scope
            .as_deref()
            .is_some_and(|scope| scope.split(',').any(|scope| scope.trim() == "gist"))
        {
            return Ok(DevicePoll::Ended("GitHub 未授予 Gist 权限。".into()));
        }
        let account = GitHub.account(&token).await?;
        self.data
            .save_login(&token, account, Some(&code.authorization))?;
        Ok(DevicePoll::LoggedIn)
    }
}

fn client_id() -> &'static str {
    option_env!("MYST_GITHUB_CLIENT_ID")
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_CLIENT_ID)
}

fn valid_user_code(code: &str) -> bool {
    (5..=24).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn map_verdict(verdict: PollVerdict, code: &mut DeviceCode, interval: Option<u64>) -> DevicePoll {
    match verdict {
        PollVerdict::Pending => DevicePoll::Pending,
        PollVerdict::SlowDown => {
            code.interval = code
                .interval
                .saturating_add(Duration::from_secs(5))
                .max(Duration::from_secs(interval.unwrap_or(0).min(120)));
            code.next_poll = Instant::now() + code.interval;
            DevicePoll::Retry("GitHub 要求延长设备授权轮询间隔。".into())
        }
        PollVerdict::Retryable(message) => {
            code.next_poll = Instant::now() + code.interval.saturating_mul(2);
            DevicePoll::Retry(message)
        }
        PollVerdict::Denied => DevicePoll::Ended("你拒绝了 GitHub 授权。".into()),
        PollVerdict::Expired => DevicePoll::Ended("设备码已过期，请重新登录。".into()),
        _ => DevicePoll::Ended("GitHub 未完成设备授权。请重新登录或填写 PAT。".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_poll_slowdown_and_retry_keep_the_device_code_without_exposing_unknown_errors()
    {
        let start = Instant::now();
        let mut device = DeviceCode {
            user_code: "ABCD-1234".into(),
            verification_uri: VERIFICATION_URL,
            expires_at: start + Duration::from_secs(90),
            interval: Duration::from_secs(5),
            next_poll: start,
            device_code: Zeroizing::new("not-a-real-device-code".into()),
            authorization: String::new(),
        };
        assert!(valid_user_code(&device.user_code));
        assert!(!valid_user_code("https://other.invalid"));
        assert!(matches!(
            map_verdict(PollVerdict::SlowDown, &mut device, Some(6)),
            DevicePoll::Retry(_)
        ));
        assert_eq!(device.interval, Duration::from_secs(10));
        assert!(device.next_poll >= start + device.interval);
        assert!(matches!(
            map_verdict(
                PollVerdict::Retryable("synthetic".into()),
                &mut device,
                None
            ),
            DevicePoll::Retry(_)
        ));
        assert!(
            matches!(map_verdict(PollVerdict::Fatal("not-a-real-device-code".into()), &mut device, None), DevicePoll::Ended(message) if !message.contains("not-a-real-device-code"))
        );
    }
}
