//! Constant-time session token auth, 6-digit one-time pairing PIN, and dark VR keypad HTML.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub const PAIRING_PIN_TTL: Duration = Duration::from_secs(600);
pub const PAIRING_PIN_MAX_FAILS: u32 = 5;

pub const PAIRING_KEYPAD_HTML: &[u8] = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,user-scalable=no">
<title>DoRobot PICO 4 配对</title>
<style>
  *{box-sizing:border-box}
  body{margin:0;min-height:100vh;background:#0a0e14;color:#eef2f7;font:15px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI","Microsoft YaHei",sans-serif;display:flex;align-items:center;justify-content:center;padding:16px}
  .card{width:100%;max-width:380px;background:#131a24;border:1px solid #2b384c;border-radius:16px;padding:22px;text-align:center}
  h1{margin:0 0 6px;font-size:20px}
  p{margin:0 0 16px;color:#9eb0c9;font-size:13px}
  .boxes{display:flex;justify-content:center;gap:8px;margin-bottom:14px}
  .box{width:42px;height:52px;border-radius:10px;border:1px solid #41516a;background:#0c1118;font:700 24px/50px ui-monospace,monospace;color:#eef2f7}
  .box.filled{border-color:#60a5fa;color:#93c5fd}
  .err{min-height:22px;color:#ff8080;font-size:13px;margin-bottom:10px}
  .pad{display:grid;grid-template-columns:repeat(3,1fr);gap:10px}
  button{height:58px;border-radius:12px;border:1px solid #3c4c63;background:#1b2534;color:#eef2f7;font-size:22px;font-weight:700;cursor:pointer}
  button:active{background:#2557a7;border-color:#60a5fa}
  button.fn{font-size:16px;background:#151d29;color:#b8c7dc}
  button.go{grid-column:span 3;height:52px;margin-top:6px;background:#2557a7;border-color:#3b76d1;font-size:16px}
  button:disabled{opacity:.5;cursor:not-allowed}
</style>
</head>
<body>
<div class="card">
  <h1>输入 6 位配对码</h1>
  <p>Enter the 6-digit PIN shown in DoRobot Studio</p>
  <div class="boxes" id="boxes"></div>
  <div class="err" id="err"></div>
  <div class="pad" id="pad"></div>
  <button class="go" id="go" disabled>连接头显 / Connect</button>
</div>
<script>
(()=>{
  let pin='';
  const boxes=document.getElementById('boxes'),err=document.getElementById('err'),go=document.getElementById('go'),pad=document.getElementById('pad');
  function draw(){
    boxes.innerHTML='';
    for(let i=0;i<6;i++){const d=document.createElement('div');d.className='box'+(pin[i]?' filled':'');d.textContent=pin[i]||'·';boxes.appendChild(d);}
    go.disabled=pin.length!==6;
  }
  async function submit(){
    if(pin.length!==6)return;
    go.disabled=true;err.textContent='';
    try{
      const r=await fetch('/api/pair',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({pin})});
      const j=await r.json().catch(()=>({}));
      if(r.ok&&j.redirect_url){location.replace(j.redirect_url);return;}
      err.textContent=j.locked?'错误次数过多，配对已锁定，请在 Studio 中手动解锁/刷新配对码':(j.error_code==='E_PIN_EXPIRED'?'配对码已过期，已自动刷新':'配对码错误，请重试');
      pin='';draw();
    }catch(e){err.textContent='网络错误，请重试';draw();}
  }
  ['1','2','3','4','5','6','7','8','9','清空','0','删除'].forEach(k=>{
    const b=document.createElement('button');b.textContent=k;
    if(k==='清空'||k==='删除')b.className='fn';
    b.onclick=()=>{err.textContent='';if(k==='清空')pin='';else if(k==='删除')pin=pin.slice(0,-1);else if(pin.length<6)pin+=k;draw();if(pin.length===6)submit();};
    pad.appendChild(b);
  });
  go.onclick=submit;
  document.addEventListener('keydown',ev=>{
    if(/^[0-9]$/.test(ev.key)&&pin.length<6){pin+=ev.key;draw();if(pin.length===6)submit();}
    else if(ev.key==='Backspace'){pin=pin.slice(0,-1);draw();}
    else if(ev.key==='Enter'&&pin.length===6)submit();
  });
  draw();
})();
</script>
</body>
</html>
"#.as_bytes();

/// Constant-time comparison via SHA-256 digests so differing lengths do not leak timing.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    ha.as_slice().ct_eq(hb.as_slice()).into()
}

/// Generate a 128-bit URL-safe random session token from OS CSPRNG UUIDv4 entropy.
pub fn generate_session_token() -> String {
    let mut hasher = Sha256::new();
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    let digest = hasher.finalize();
    URL_SAFE_NO_PAD.encode(&digest[..16])
}

fn generate_six_digit_pin() -> String {
    let val = loop {
        // Rejection-sample OS CSPRNG bytes to eliminate modulo bias.
        let digest = Sha256::digest(Uuid::new_v4().as_bytes());
        let n = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
        const LIMIT: u32 = (u32::MAX / 1_000_000) * 1_000_000;
        if n < LIMIT {
            break n % 1_000_000;
        }
    };
    format!("{val:06}")
}

pub fn format_pin(pin: &str) -> String {
    if pin.len() == 6 {
        format!("{}-{}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

#[derive(Clone, Debug)]
pub struct PinInfo {
    #[cfg(test)]
    pub pin: String,
    pub pin_formatted: String,
    #[cfg(test)]
    pub reason: &'static str,
}

struct PinInner {
    pin: String,
    session_token: String,
    expires_at: Instant,
    failed_attempts: u32,
    locked: bool,
}

pub struct PairingPinState {
    inner: Mutex<PinInner>,
    on_rotate: Box<dyn Fn(&PinInfo) + Send + Sync>,
}

impl PairingPinState {
    pub fn new(
        session_token: String,
        on_rotate: impl Fn(&PinInfo) + Send + Sync + 'static,
    ) -> Self {
        let pin = generate_six_digit_pin();
        Self {
            inner: Mutex::new(PinInner {
                pin,
                session_token,
                expires_at: Instant::now() + PAIRING_PIN_TTL,
                failed_attempts: 0,
                locked: false,
            }),
            on_rotate: Box::new(on_rotate),
        }
    }

    pub fn session_token(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_token
            .clone()
    }

    pub fn verify_token(&self, presented: &str) -> bool {
        let trimmed = presented.trim();
        if trimmed.is_empty() {
            return false;
        }
        let current = self.session_token();
        constant_time_eq(trimmed.as_bytes(), current.as_bytes())
    }

    #[cfg(test)]
    pub fn current_pin(&self) -> String {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).pin.clone()
    }

    pub fn current_pin_formatted(&self) -> String {
        let pin = self.inner.lock().unwrap_or_else(|e| e.into_inner()).pin.clone();
        format_pin(&pin)
    }

    #[cfg(test)]
    pub fn is_locked(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).locked
    }

    pub fn unlock_and_rotate(&self) -> PinInfo {
        self.rotate_inner("manual_unlock", true, true)
    }

    pub fn rotate(&self, reason: &'static str) -> PinInfo {
        self.rotate_inner(reason, false, false)
    }

    pub fn rotate_if_expired(&self) -> Option<PinInfo> {
        let now = Instant::now();
        let new_pin = generate_six_digit_pin();
        let formatted = format_pin(&new_pin);
        let info = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.locked || (!guard.pin.is_empty() && now <= guard.expires_at) {
                return None;
            }
            guard.pin = new_pin.clone();
            guard.expires_at = now + PAIRING_PIN_TTL;
            guard.failed_attempts = 0;
            PinInfo {
                #[cfg(test)]
                pin: new_pin,
                pin_formatted: formatted,
                #[cfg(test)]
                reason: "expired",
            }
        };
        (self.on_rotate)(&info);
        Some(info)
    }

    fn rotate_inner(&self, reason: &'static str, rotate_token: bool, clear_lock: bool) -> PinInfo {
        #[cfg(not(test))]
        let _ = reason;
        let new_pin = generate_six_digit_pin();
        let formatted = format_pin(&new_pin);
        let new_token = if rotate_token {
            Some(generate_session_token())
        } else {
            None
        };
        let active_token = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.pin = new_pin.clone();
            if let Some(tok) = new_token {
                guard.session_token = tok;
            }
            guard.expires_at = Instant::now() + PAIRING_PIN_TTL;
            guard.failed_attempts = 0;
            if clear_lock {
                guard.locked = false;
            }
            guard.session_token.clone()
        };
        let info = PinInfo {
            #[cfg(test)]
            pin: new_pin,
            pin_formatted: formatted,
            #[cfg(test)]
            reason,
        };
        let _ = active_token;
        (self.on_rotate)(&info);
        info
    }

    #[cfg(test)]
    pub fn expire_now_for_test(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.expires_at = Instant::now() - Duration::from_secs(1);
    }

    pub fn verify(&self, supplied: &str) -> (u16, Value) {
        let clean: String = supplied
            .chars()
            .filter(|c| !matches!(c, '-' | ' ' | '\t'))
            .collect();
        let now = Instant::now();
        let candidate_pin = generate_six_digit_pin();
        let (status, body, rotated_info) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.locked {
                (
                    429,
                    json!({
                        "ok": false,
                        "error_code": "E_PIN_LOCKED",
                        "locked": true,
                        "recoverable": false,
                        "error": "Pairing locked after too many failed attempts; operator must unlock/rotate PIN in Studio"
                    }),
                    None,
                )
            } else if guard.pin.is_empty() || now > guard.expires_at {
                guard.pin = candidate_pin.clone();
                guard.expires_at = now + PAIRING_PIN_TTL;
                guard.failed_attempts = 0;
                let info = PinInfo {
                    #[cfg(test)]
                    pin: candidate_pin.clone(),
                    pin_formatted: format_pin(&candidate_pin),
                    #[cfg(test)]
                    reason: "expired",
                };
                (
                    401,
                    json!({
                        "ok": false,
                        "error_code": "E_PIN_EXPIRED",
                        "recoverable": true,
                        "error": "PIN expired; rotated"
                    }),
                    Some(info),
                )
            } else if clean.len() == 6
                && clean.is_ascii()
                && clean.bytes().all(|b| b.is_ascii_digit())
                && constant_time_eq(clean.as_bytes(), guard.pin.as_bytes())
            {
                let redirect_token = guard.session_token.clone();
                guard.pin = candidate_pin.clone();
                guard.expires_at = now + PAIRING_PIN_TTL;
                guard.failed_attempts = 0;
                let info = PinInfo {
                    #[cfg(test)]
                    pin: candidate_pin.clone(),
                    pin_formatted: format_pin(&candidate_pin),
                    #[cfg(test)]
                    reason: "redeemed",
                };
                (
                    200,
                    json!({
                        "ok": true,
                        "redirect_url": format!("/?token={redirect_token}")
                    }),
                    Some(info),
                )
            } else {
                guard.failed_attempts = guard.failed_attempts.saturating_add(1);
                if guard.failed_attempts >= PAIRING_PIN_MAX_FAILS {
                    guard.locked = true;
                    (
                        429,
                        json!({
                            "ok": false,
                            "error_code": "E_PIN_LOCKED",
                            "locked": true,
                            "recoverable": false,
                            "error": "Too many failed attempts; pairing locked until operator unlocks/rotates PIN in Studio"
                        }),
                        None,
                    )
                } else {
                    let rem = PAIRING_PIN_MAX_FAILS - guard.failed_attempts;
                    (
                        401,
                        json!({
                            "ok": false,
                            "error_code": "E_UNAUTHORIZED",
                            "recoverable": true,
                            "attempts_remaining": rem,
                            "error": "Invalid pairing PIN"
                        }),
                        None,
                    )
                }
            }
        };
        if let Some(info) = rotated_info {
            (self.on_rotate)(&info);
        }
        (status, body)
    }
}
