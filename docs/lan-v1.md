# 局域网公共模块 v1

## 功能与边界

`lan` 提供配对邀请、设备凭据、控制租约、限速和浏览器请求校验。`lan-tls` 包含 `lan`，另提供实例私有 CA 和服务证书。两个功能均默认关闭，不改变现有回环 JSON-RPC 服务。本模块不依赖 axum、hyper 或 Tauri，不提供 HTTP 路由。

产品使用 `cargo add trm-app-protocol --features lan`，需要 TLS 时改用 `--features lan-tls`；使用 Git 依赖的产品继续按其固定提交策略接入。RVC 与 GSV 各自保存独立的数据文件、实例编号和 CA。

所有公开时间戳均为 Unix 毫秒。`Clock::now_ms` 可注入测试时间，约定时间不倒退。默认 `SystemClock` 使用系统时间作为起点，并以单调时钟计算后续时间。

## 接口一览

| 模块 | 主要接口 | 语义 |
| --- | --- | --- |
| `invite` | `InviteManager::new / with_config / with_clock`、`create`、`redeem_ticket`、`redeem_code` | 同时维护一张有效邀请，两种兑换方式共享失效状态与失败次数。 |
| `devices` | `DeviceStore::open / with_clock`、`instance`、`pair`、`authorize`、`list`、`revoke`、`rename`、`touch`、`subscribe` | 设备级凭据、持久化及变更通知。 |
| `devices` | `validate_device`、`Device`、`DeviceKind`、`Caller`、`Credential`、`DeviceEvent` | 编号和名称校验；公开设备信息不含凭据摘要。 |
| `lease` | `LeaseManager::default / new / with_clock`、`acquire`、`renew`、`release`、`check`、`check_caller` | 远端单写租约及代次校验。 |
| `lease` | `current`、`next_expiry`、`renew_interval`、`revoke_remote`、`subscribe` | 状态快照、到期处理、本机收回及事件订阅。 |
| `lease` | `Holder`、`Lease`、`ActiveLease`、`ControlCaller`、`LeaseEvent` | 设备与控制会话、租约编号、代次及本机身份。 |
| `limit` | `RateLimiter::new / with_clock`、`check / check_n`、`cleanup`、`key_count` | 按来源或设备计费的有界令牌桶。 |
| `web` | `check_origin`、`CsrfSession::new / token`、`verify_csrf`、`cookie_name`、`set_cookie` | 仅处理字符串，不绑定 HTTP 框架。 |
| `tls` | `TlsIdentity::open / with_clock`、`server_config`、`fingerprint`、`ca_certificate`、`leaf_certificate` | 持久身份、证书轮换及公开证书读取。 |
| 公共类型 | `ErrorCode`、`LanError`、`ConfigError`、`Fingerprint` | 统一错误码、本地诊断、配置错误及双格式 CA 指纹。 |

## 邀请与凭据

`Invite` 包含 `ticket`、`code`、`expires_at`、`instance` 和可选 `fingerprint`。票据为 32 字节系统随机数的十六进制表示；数字码保留前导零，通过拒绝采样生成。模块内只保留两者的摘要。

`InviteConfig` 默认有效期为 120 秒、最大失败次数为 5。创建新邀请立即替换旧邀请，并避免沿用当前邀请的数字码。票据与数字码任意一种成功兑换后，两者同时失效。错误票据和错误数字码共同消耗本次邀请的失败次数。过期、错误和已兑换统一返回 `InviteError::Invalid`，序列化为 `invalid_invite`。

两种兑换入口共用 `source_limit`，按调用方提供的来源限速，触发限速返回 `InviteError::RateLimited`。被限速的请求不进行兑换，也不消耗邀请失败次数。刷新邀请不会重置来源限速。来源键应取自产品确认的连接地址，不能直接使用请求正文中的任意来源字符串。

兑换返回不能克隆或反序列化的 `RedeemedInvite`。`DeviceStore::pair` 消耗该证明，并核对实例编号，然后返回一次 `Credential` 明文。校验设备信息可以在兑换前调用 `validate_device`；兑换后若持久化失败，需要重新创建邀请。

`DeviceStore::open(path)` 接受 JSON 文件路径。文件不存在时生成实例编号；已有文件只读取和验证。损坏文件返回 `storage_failed`，不会覆盖或生成另一份身份。每个文件在一个进程中只打开一个管理器，通过 `Arc` 共享；本模块不提供跨进程文件锁。

设备文件保存实例编号、设备编号、名称、种类、SHA-256 凭据摘要、配对时间和最后在线时间。`DeviceKind` 序列化为 `app`、`browser` 或 `tool`。凭据原文不保存在文件或管理器中。`authorize` 对摘要作常量时间比较，返回设备编号、名称和种类组成的 `Caller`，无效凭据返回 `None`。

设备编号为 1 至 80 位 ASCII 字母、数字和连字符。名称去除控制字符后截取前 80 个 Unicode 字符，不能为空白，保留其余空格。对同一编号再次配对会替换旧凭据。

写入使用同目录临时文件、同步落盘和改名；写入成功后才替换内存中的授权状态并发布事件。`list` 不返回摘要。`revoke` 立即使凭据失效，重复撤销不存在的编号不产生新事件。`rename` 立即持久化。`touch` 每次更新内存在线时间，单纯在线更新时间的写盘在整个库内至少间隔 60 秒；配对、撤销和改名仍立即写盘，并保存当时的在线时间。

`subscribe` 返回 `broadcast::Receiver<DeviceEvent>`，事件为 `Paired`、`Revoked`、`Renamed`。产品收到撤销事件后关闭对应连接，并在每次请求时重新授权。相同编号重新配对时也应废弃旧连接。接收器报告 `Lagged` 时重新读取列表和授权状态。

```rust
use trm_app_protocol::lan::{
    devices::{validate_device, DeviceKind, DeviceStore},
    invite::InviteManager,
    web::{cookie_name, set_cookie, CsrfSession},
};

fn pair_browser(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let devices = DeviceStore::open(path)?;
    let invitations = InviteManager::new(devices.instance());
    let invite = invitations.create(None)?;
    // 产品向本机用户展示 invite，浏览器通过 POST 提交票据或六位码。
    validate_device("browser-1", "手机")?;
    let proof = invitations.redeem_code(&invite.code, "192.168.1.20")?;
    let credential = devices.pair(proof, "browser-1", "手机", DeviceKind::Browser)?;
    let name = cookie_name("gsv", &credential.instance)?;
    let set_cookie_header = set_cookie(&name, &credential.token, false)?;
    let csrf = CsrfSession::new()?;
    // 产品设置 set_cookie_header，并将 csrf 保存在此浏览器会话的服务端状态中。
    // 只从已认证的会话接口返回 csrf.token()，前端将其保存在内存。
    drop((set_cookie_header, csrf));
    Ok(())
}
```

## 控制租约

`Holder { device_id, session_id }` 区分同一设备上的不同控制会话。产品从已认证设备和服务端会话构造持有人，不能信任正文中的设备编号。

`LeaseConfig` 默认有效期为 30 秒、建议续租间隔为 10 秒、事件容量为 64。有效期和续租间隔可以配置，续租间隔必须短于有效期。

`acquire(holder, false)` 在无人持有时成功；他人持有时返回 `LeaseError::Busy { holder }`。`takeover = true` 允许其他远端会话立即接管。同一持有人重复获取返回原租约，不延长时间，也不重复发布获取事件。每次新授予租约均生成新编号并递增代次；释放、到期或本机收回之后也不会复用旧代次。

`renew(id)` 延长有效期，保持编号和代次；`release(id)` 立即释放。空编号返回 `ControlRequired`，非空但无效的编号、到期租约或旧代次返回 `ControlLost`。续租只改变截止时间，不产生额外事件。

`check(id, generation)` 检查编号、代次和有效期。若租约来自请求正文或广播可见状态，应调用 `check_caller(ControlCaller::Remote { holder, lease_id, generation })`，同时验证实际持有人。`ControlCaller::Local` 仅由可信本机调用路径构造，始终允许操作；该枚举不能从远程请求反序列化。本机普通操作不自动释放远端租约，显式调用 `revoke_remote` 才收回。

获取、续租、释放、校验、到期和事件发送在同一个互斥锁中完成。`LeaseEvent` 包含 `Acquired`、`Released`、`Expired`、`TakenOver` 和 `RevokedByLocal`，携带相应的新旧租约及持有人；接管只发送一个 `TakenOver`。产品可据此定向转发 `control.lost`。事件丢失后应读取 `current` 重新同步。

模块不启动后台任务。请求或 `current / next_expiry` 会检查到期，并且只发布一次过期事件。产品可以读 `next_expiry`，等待到该时间后再次调用；续租可能使原定时器提前唤醒，此时读取新的截止时间即可。

检查结果只代表检查时刻。产品应在业务执行队列中、实际修改状态之前重新校验，并将接管、撤销和业务写入放入同一产品执行序列，避免已排队的旧代次请求在接管后继续执行。租约到期本身不停止产品已启动的引擎或任务。

## 限速与浏览器工具

`LimitConfig` 提供 `capacity`、`refill_per_second`、`max_keys`、`max_key_bytes`、`idle_ttl`、`cleanup_interval`。默认分别为 5、0.1、1024、256、300 秒、30 秒。产品可为配对、写请求和上传分别创建限速器。`check_n` 按指定令牌数收费，余额不足不部分扣减。

请求会定期清理长时间未使用且已补满的桶；`cleanup` 可主动清理。容量耗尽时拒绝新键，不驱逐仍生效的旧桶，因此轮换来源键不能重置已有配额。键数量和每个键的长度均有上限。

`check_origin(host_header, origin_header, allowed_hosts)` 的第三个参数是**当前监听器允许的完整源地址**，例如 `["http://192.168.1.2:8787"]`。Host 本身不含协议；协议必须来自可信监听器配置，不能由 Origin 或任意转发头决定。HTTP 和 HTTPS 监听器分别传入各自列表。

检查同时核对 Host、Origin 和允许列表。协议及主机大小写按 URL 规则归一化，使用有效端口比较，因此 `https://host` 与 `https://host:443` 相同；不同协议、主机或有效端口拒绝。缺少 Origin、`null`、多源、用户信息、路径、查询参数或片段均拒绝。浏览器写请求与 WebSocket 握手都调用此检查。原生 App 和工具是否使用独立认证入口由产品规定，不能依据“缺少 Origin”自动跳过浏览器校验。

每个浏览器控制会话创建独立 `CsrfSession`。`verify_csrf(session, Some(token))` 对固定长度摘要作常量时间比较；缺失、错误或大小写改变均拒绝。`CsrfSession` 不保存设备凭据，也不管理会话生命周期。

`cookie_name(product, instance)` 生成 `trm_<产品>_<实例前8位>`。`set_cookie(name, value, https)` 生成带 `HttpOnly; SameSite=Strict; Path=/` 的会话 Cookie，无 `Domain` 属性；只有 HTTPS 时添加 `Secure`。参数必须可安全放入 Cookie。名称或值无效返回 `invalid_device`。

## axum 中间件接入示例

以下示例供使用 axum 0.8.9 的产品采用，不是本库的依赖或路由。产品已有会话解析层按 Cookie 和控制会话编号查找服务端会话，将可信的 `Arc<BrowserSession>` 放入请求扩展。`bound_lease` 是服务端为该会话记录的租约，不从请求正文构造。这里先验证此绑定，再调用 `lease.check`。

```rust
use std::sync::Arc;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::Response,
    Extension, Json,
};
use trm_app_protocol::lan::{
    devices::DeviceStore,
    lease::{Lease, LeaseManager},
    web::{check_origin, verify_csrf, CsrfSession},
    ErrorCode,
};

pub struct LanState {
    pub devices: Arc<DeviceStore>,
    pub lease: Arc<LeaseManager>,
    pub allowed_hosts: Vec<String>,
    pub cookie_name: String,
}

pub struct BrowserSession {
    pub device_id: String,
    pub csrf: CsrfSession,
    pub bound_lease: Option<Lease>,
}

type Rejection = (StatusCode, Json<ErrorCode>);

fn reject(code: ErrorCode) -> Rejection {
    let status = match code {
        ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::ControlBusy | ErrorCode::ControlLost => StatusCode::CONFLICT,
        _ => StatusCode::FORBIDDEN,
    };
    (status, Json(code))
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = text(headers, header::COOKIE.as_str())?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .filter_map(|(key, value)| (key == name).then_some(value));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

pub async fn browser_write_guard(
    State(state): State<Arc<LanState>>,
    Extension(session): Extension<Arc<BrowserSession>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Rejection> {
    let headers = request.headers();
    let token = cookie(headers, &state.cookie_name)
        .ok_or_else(|| reject(ErrorCode::Unauthorized))?;
    let caller = state.devices.authorize(token)
        .ok_or_else(|| reject(ErrorCode::Unauthorized))?;
    if caller.device_id != session.device_id {
        return Err(reject(ErrorCode::Unauthorized));
    }
    let allowed: Vec<&str> = state.allowed_hosts.iter().map(String::as_str).collect();
    check_origin(
        text(headers, header::HOST.as_str()).unwrap_or(""),
        text(headers, header::ORIGIN.as_str()),
        &allowed,
    ).map_err(reject)?;
    verify_csrf(&session.csrf, text(headers, "x-csrf-token")).map_err(reject)?;
    let id = text(headers, "x-lease-id").unwrap_or("");
    let generation = text(headers, "x-lease-generation")
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| reject(ErrorCode::ControlRequired))?;
    let bound = session.bound_lease.as_ref()
        .ok_or_else(|| reject(ErrorCode::ControlRequired))?;
    if id != bound.id || generation != bound.generation {
        return Err(reject(ErrorCode::ControlLost));
    }
    state.lease.check(id, generation).map_err(|error| reject(error.code()))?;
    request.extensions_mut().insert(caller);
    Ok(next.run(request).await)
}
```

若产品没有服务端绑定租约快照，应保存已认证的 `Holder`，用 `check_caller` 一次完成持有人、编号、代次和到期检查。中间件校验不替代业务执行前的校验。配对与撤销等需要写盘的同步方法可在产品的 `spawn_blocking` 任务中调用。

## 证书身份

`TlsIdentity::open(path)` 持久化一个实例专用 JSON 身份文件，内含 ECDSA P-256 CA、CA 私钥以及可选的叶证书和叶私钥。CA 有效期为 20 个日历年；叶证书有效期为 90 天。文件必须放在产品本机私有数据目录，不能放进静态资源目录或通过接口导出。Unix 下新文件权限为 `0600`，Windows 下继承目标目录权限。

`server_config(addresses)` 接受 `&[IpAddr]`，去重和排序后签发包含全部 IPv4／IPv6 SAN 的叶证书。地址顺序改变不重签；地址集合改变，或叶证书剩余有效期不大于 30 天时重签。叶证书及私钥一并持久化，重启后继续复用。损坏或密钥不匹配的文件报错，不自动更换 CA。CA 剩余寿命不足以签发 90 天证书时也报错，由产品明确处理重新配对。

返回值是 `rustls::ServerConfig`，可直接用于 `tokio_rustls::TlsAcceptor::from(Arc::new(config))`。配置显式使用 ring provider，不修改进程全局 provider。更新配置后由产品将新配置用于后续连接，既有连接不由本模块管理；产品按自己的协议需要设置 ALPN。

`fingerprint` 返回 **CA 公钥 SPKI DER 的 SHA-256**，分别编码为小写十六进制及带填充的标准 base64，不是整个证书的摘要。`ca_certificate` 和 `leaf_certificate` 只返回公开 DER 证书。App 从二维码取得预期指纹，核对收到的 CA 公钥后，只信任该实例 CA，并继续验证服务端 IP SAN、证书链和有效期。TLS 测试使用仅包含该 CA 的自定义 rustls 校验器，验证正确 CA 成功、另一 CA 失败及错误 IP 失败。

## 错误与依赖

`ErrorCode` 序列化为字符串：`invalid_invite`、`rate_limited`、`unauthorized`、`control_required`、`control_busy`、`control_lost`、`origin_rejected`、`csrf_rejected`、`invalid_device`、`storage_failed`。

`InviteError::code` 和 `LeaseError::code` 映射至同一枚举；`Busy` 另保留当前持有人。`LanError` 包含该枚举及本地诊断文本，产品向远端返回错误码，在本机记录诊断。构造器的无效配置使用独立 `ConfigError`，不扩充协议错误码。

2026-12-01 核对并通过 `cargo add` 加入的直接可选依赖如下；确切解析结果保存在 `Cargo.lock`。

| 功能 | 依赖版本 | 用途 |
| --- | --- | --- |
| `lan` | `getrandom 0.4.3` | 系统随机票据、凭据及 CSRF。 |
| `lan` | `subtle 2.6.1` | 常量时间比较。 |
| `lan` | `url 2.5.9` | Origin 解析及有效源地址比较。 |
| `lan-tls` | `rcgen 0.14.10` | CA 与叶证书签发。 |
| `lan-tls` | `rustls 0.23.46` | TLS 配置和握手。 |
| `lan-tls` | `time 0.3.55` | 证书有效期。 |
| `lan-tls` | `base64 0.23.1` | 公钥指纹编码。 |
| `lan-tls` | `x509-parser 0.18.1` | 持久证书、密钥、签名及 SAN 一致性校验。 |

证书接口以 [rcgen 0.14.10 文档](https://docs.rs/rcgen/0.14.10/rcgen/) 和 [rustls 0.23.46 文档](https://docs.rs/rustls/0.23.46/rustls/) 为准。`rustls 0.24.0-dev.3` 是预发布版，本模块使用稳定的 0.23 系列。

[tokio-tungstenite 0.30.0](https://docs.rs/crate/tokio-tungstenite/0.30.0/source/Cargo.toml) 的可选 TLS 依赖使用 `rustls 0.23` 和 `tokio-rustls 0.26`。产品兼容性验证组合为 `tokio-tungstenite =0.30.0`、`tokio-rustls 0.26.6`、RVC 当前的 [axum 0.8.9](https://docs.rs/axum/0.8.9/axum/)。这些产品接入依赖不加入本库的默认依赖。
