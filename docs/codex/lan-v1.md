# 任务卡：`lan` 功能（局域网配对、设备凭据、控制租约、证书身份）

## 背景

RVC Fabric 与 GPT-SoVITS Fabric 都要让局域网里的已配对设备遥控桌面软件。方案见：

- `F:\Dev\Turing-Mirror\RVC-Fabric\docs\lan-control-v1.md`（Neptune 分支）
- `F:\Dev\Turing-Mirror\GPT-SoVITS-Fabric\docs\lan-web-v1.md`（Neptune 分支）

两者共用的部分放进本库，作为可选功能 `lan`（以及依赖它的 `lan-tls`）。不开启时，本库现有行为、依赖和公开接口完全不变。现有回环 JSON-RPC 服务器（`server.rs`）不改。

参考现有实现：`F:\Dev\Turing-Mirror\RVC-Fabric\app\src-tauri\src\mobile\pairing.rs`（一次性票据、设备凭据摘要、撤销、原子写文件）。新模块要能替换它，RVC 迁移在下一张卡做，本卡不改 RVC 和 GSV。

## 范围

新建 `src/lan/` 模块（`lan` 功能下编译），与 Web 框架无关：不依赖 axum、hyper、Tauri。产品自己把这些类型接进各自的 HTTP 服务。

### 1. 邀请（`lan::invite`）

- `Invite`：一次邀请同时生成高熵票据（32 字节随机数，十六进制）和六位数字码，两者对应同一邀请。默认有效期 120 秒，可配置。
- 同一时间只有一个有效邀请；新建邀请使旧邀请立即失效。任一方式兑换成功后，两者一起失效。
- 六位码兑换：按来源（调用方传入的字符串，如 IP）限速；同一邀请累计 5 次失败后失效（次数可配置）。失败统一返回 `InviteError::Invalid`，不区分过期、错码、已用。
- 票据兑换同样失败计数。比较使用常量时间比较。
- 邀请内容（二维码载荷）由产品自行组装，本模块只提供票据、六位码、过期时间、实例编号、可选的证书指纹字段。

### 2. 设备凭据库（`lan::devices`）

- `DeviceStore::open(path)`：JSON 文件，原子写（临时文件再改名），与 `pairing.rs` 相同的方式。保存实例编号（首次生成）、设备列表（编号、名称、凭据摘要、配对时间、最后在线时间、种类 `app` / `browser` / `tool`）。
- 兑换邀请成功后签发凭据：32 字节随机数，返回明文一次，库里只存 SHA-256 摘要。
- `authorize(token) -> Option<Caller>`：常量时间比较摘要。`Caller` 含设备编号、名称、种类。
- `revoke(id)`、`list()`（不含摘要）、`rename(id, name)`、`touch(id)`（更新最后在线，节流写盘，至少间隔 60 秒）。
- 设备编号与名称的校验规则沿用 `pairing.rs`（编号 1 到 80 位字母数字和连字符；名称去控制字符、最多 80 字符、不能为空白）。
- 撤销通知：提供 `subscribe()` 返回 `tokio::sync::broadcast::Receiver<DeviceEvent>`（`Paired`、`Revoked`、`Renamed`），产品据此断开连接。

### 3. 控制租约（`lan::lease`）

单写多读。语义：

- 持有人是 `Holder { device_id, session_id }`。`Local` 表示电脑本机，始终可以操作，不需要租约。
- `acquire(holder, takeover: bool)`：无人持有时直接获得；他人持有时，`takeover = false` 返回 `Busy { holder }`，`takeover = true` 由新持有人接管（远端之间允许一键接管）。成功返回 `Lease { id, generation, expires_at }`。
- 有效期 30 秒、建议每 10 秒续租，两者可配置。`renew(lease_id)` 延长；`release(lease_id)` 立即释放；过期自动视为释放。
- `generation` 每次易主时递增。`check(lease_id, generation)` 用于写请求校验：代次过期或租约无效返回 `ControlRequired` 或 `ControlLost`。
- `revoke_remote()`：本机收回控制权，使当前远端租约失效。
- 所有操作在一个 `Mutex` 内原子完成。状态变化通过 `broadcast` 推送 `LeaseEvent`（`Acquired`、`Released`、`Expired`、`TakenOver`、`RevokedByLocal`），产品转发为 `control.lost` 等消息。
- 到期检查不需要后台线程：每次调用时按当前时间判定；另提供 `next_expiry()` 方便产品定时推送过期事件。时间来源可注入（测试用）。

### 4. 限速（`lan::limit`）

- 令牌桶，按键（来源地址或设备编号）计数，可配置速率与容量；定期清理长时间不用的键，内存有上限。
- 供配对、写请求、上传入口使用。

### 5. 请求校验工具（`lan::web`）

只处理字符串与字节，不依赖框架：

- `check_origin(host_header, origin_header, allowed_hosts)`：Origin 必须与 Host 完全一致（协议、主机、端口）；缺少 Origin 的写请求拒绝。
- CSRF 令牌：每个浏览器会话生成随机令牌，`verify_csrf(session, token)` 常量时间比较。
- Cookie 名称生成（每实例独立，如 `trm_<产品>_<实例前 8 位>`），以及 `Set-Cookie` 字符串构造：`HttpOnly`、`SameSite=Strict`、`Path=/`、仅本主机；HTTPS 时加 `Secure`，HTTP 时不加。

### 6. 证书身份（`lan::tls`，功能 `lan-tls`）

- 用 `rcgen` 生成并持久化实例私有 CA（ECDSA P-256，有效期 20 年），私钥文件只在本机。
- `server_config(addresses)`：用 CA 签发包含当前所有地址（IP SAN）的叶证书（有效期 90 天，到期前 30 天或地址变化时重签），返回 `rustls::ServerConfig`（`tokio-rustls` 可直接用）。
- `fingerprint()`：CA 公钥 SPKI 的 SHA-256，十六进制与 base64 两种形式，放进配对二维码。
- 依赖版本选当前稳定版，写进完成说明。确认与 `tokio-tungstenite =0.30.0`、`axum`（RVC 现用版本）兼容。

## 错误码

统一枚举，序列化为小写下划线字符串，供两个产品原样返回：`invalid_invite`、`rate_limited`、`unauthorized`、`control_required`、`control_busy`、`control_lost`、`origin_rejected`、`csrf_rejected`、`invalid_device`、`storage_failed`。

## 测试

每个子模块有单元测试，至少覆盖：

- 邀请：二维码与六位码互斥失效、新邀请使旧邀请失效、过期、五次失败后失效、限速。
- 凭据：明文不落盘、撤销后立即失效且重新打开文件仍失效、撤销事件推送、损坏文件报错不覆盖。
- 租约：获取、忙、接管代次递增、续租、过期（注入时间）、旧代次校验失败、本机收回、事件顺序。
- 限速：突发、恢复、键数量上限。
- Origin 与 CSRF：端口不同、协议不同、缺失、大小写。
- TLS：重新打开后 CA 指纹不变；地址变化重签叶证书；叶证书由 CA 签发且含全部 IP SAN；用 `rustls` 客户端加自定义校验（只信任该 CA）握手成功，换一个 CA 失败。

`cargo test --features lan-tls` 与 `cargo test`（不开功能）都要通过；`cargo clippy --all-targets --features lan-tls -- -D warnings` 无警告。

## 文档

`docs/lan-v1.md`：接口一览、各类型的语义、产品接入示例（axum 中间件怎样调用 `authorize`、`check_origin`、`lease.check`）。用正式书面中文。

## 不做的事

- 不改 RVC、GSV 仓库。
- 不写 HTTP 服务器或路由。
- 不提交、不推送；完成后在本卡末尾写「完成说明」：新增文件、公开接口、依赖与版本、测试结果。

## 完成说明

完成日期：2026-12-01。

### 文件与实现

- 新增 `src/lan/mod.rs`、`clock.rs`、`storage.rs`、`invite.rs`、`devices.rs`、`lease.rs`、`limit.rs`、`web.rs`、`tls.rs`。全部代码位于 `src/lan/`；TLS 仅在 `lan-tls` 下编译。
- 新增 `docs/lan-v1.md`，说明接口、默认值、错误、持久化语义、会话与持有人绑定、axum 中间件及 TLS 接入；README 已增加文档入口。
- `Cargo.toml` 和 `Cargo.lock` 增加可选依赖及 `lan / lan-tls` 功能，`src/lib.rs` 增加条件模块声明。未开启功能时，修改前后的默认依赖树（含版本与启用的依赖功能）完全一致。
- 邀请支持票据与六位码的原子兑换、刷新失效、过期、共享失败次数和来源限速。兑换证明只能使用一次，且绑定凭据库实例。
- 凭据库只持久化 SHA-256 摘要；原子写入成功后才变更授权状态并发送事件。在线时间在内存中实时更新，单纯在线更新时间的写盘全库至少间隔 60 秒。
- 租约获取、接管、续租、释放、校验、到期和事件发送在同一互斥锁内处理；支持注入时间、本机无租约操作及设备与控制会话绑定。
- CA 和叶证书均持久化；CA 使用 ECDSA P-256，有效期为 20 个日历年。叶证书包含全部 IP SAN，有效期 90 天，地址集合改变或进入最后 30 天时重签；CA SPKI 指纹保持稳定。

### 公开接口

| 模块 | 接口 |
| --- | --- |
| 公共类型与时间 | `ErrorCode`、`LanError`、`ConfigError`、`Fingerprint`、`Clock`、`SystemClock`。 |
| 邀请 | `InviteConfig`、`Invite`、`InviteError`、`RedeemedInvite`；`InviteManager::new / with_config / with_clock / create / redeem_ticket / redeem_code`。 |
| 凭据 | `DeviceKind`、`Device`、`Caller`、`Credential`、`DeviceEvent`、`validate_device`；`DeviceStore::open / with_clock / instance / pair / authorize / list / revoke / rename / touch / subscribe`。 |
| 租约 | `Holder`、`Lease`、`ActiveLease`、`ControlCaller`、`LeaseConfig`、`LeaseError`、`LeaseEvent`；`LeaseManager::default / new / with_clock / acquire / renew / release / check / check_caller / current / next_expiry / renew_interval / revoke_remote / subscribe`。 |
| 限速 | `LimitConfig`；`RateLimiter::new / with_clock / check / check_n / cleanup / key_count`。 |
| 浏览器工具 | `check_origin`、`CsrfSession::new / token`、`verify_csrf`、`cookie_name`、`set_cookie`。 |
| TLS | `TlsIdentity::open / with_clock / server_config / fingerprint / ca_certificate / leaf_certificate`。 |

Host 本身不携带协议。`check_origin` 的允许列表采用当前监听器配置的完整源地址，包含协议、主机和端口；该约定及大小写、默认端口的处理已写入接口文档。

### 依赖与兼容性

新增的直接依赖均通过 `cargo add` 加入，并设为可选依赖：

| 功能 | 依赖与解析版本 |
| --- | --- |
| `lan` | `getrandom 0.4.3`、`subtle 2.6.1`、`url 2.5.9`。 |
| `lan-tls` | `rcgen 0.14.10`、`rustls 0.23.46`、`time 0.3.55`、`base64 0.23.1`、`x509-parser 0.18.1`。 |

版本已按完成日期的 crates.io 信息及官方文档核对；`rustls 0.24.0-dev.3` 是预发布版，采用稳定的 `0.23.46`。既有 `serde`、`serde_json`、`tokio`、`uuid`、`sha2` 和 `hex` 继续复用。

RVC 的 Neptune 分支 `Cargo.toml` 与 `Cargo.lock` 均确认使用 `axum 0.8.9`。在被忽略的 `temp/lan-v1/compat/` 中验证了 `axum =0.8.9`、`tokio-rustls 0.26.6` 和 `tokio-tungstenite =0.30.0` 的组合：文档中的两个 Rust 示例编译成功，库返回的 `ServerConfig` 可直接接入 `TlsAcceptor`，加密 WebSocket 往返测试通过。本库没有增加 axum、hyper 或 Tauri 依赖。

### 测试结果

最终代码在 Windows x64、Rust/Cargo 1.97.1、Visual Studio 2026 x64 开发环境下验证。初次构建出现过 `E0463` 和 SDK 链接路径缺失；最终使用独立的 `%TEMP%\trm-app-protocol-lan-v1-target` 构建目录及 `CARGO_BUILD_JOBS=1` 完成验证，没有修改全局工具链或提交机器专用构建配置。

| 命令或检查 | 最终结果 |
| --- | --- |
| `cargo test --features lan-tls` | 24 项单元测试、2 项既有生命周期测试通过，0 失败。 |
| `cargo test` | 2 项既有生命周期测试通过，0 失败。 |
| `cargo test --features lan` | 20 项单元测试、2 项既有生命周期测试通过，0 失败。 |
| `cargo clippy --all-targets --features lan-tls -- -D warnings` | 通过，退出码 0，无警告。 |
| `cargo test --manifest-path temp/lan-v1/compat/Cargo.toml` | axum 示例编译通过；1 项 TLS WebSocket 往返测试通过。 |
| 新增 LAN 源文件的 `rustfmt --check`、`git diff --check` | 通过。 |
| 默认功能依赖树对比 | 修改前后完全一致。 |

测试包含邀请并发兑换、失败次数与限速；凭据不落明文、重新配对、撤销持久化及通知、损坏文件不覆盖、写入失败不改变授权；租约竞争、接管、旧代次、本机收回、续租、精确到期与事件顺序；限速恢复及内存上限；Origin、CSRF 与 Cookie；CA 重开不变、证书重签、全部 IP SAN、签名验证、正确 CA 握手成功、错误 CA 和错误 IP 握手失败。

为满足指定的 Clippy 检查，对 `src/client.rs`、`src/discovery.rs`、`src/mcp.rs` 三处既有告警进行了不改变行为的等价语法调整。`tungstenite` 的握手回调要求返回其固定的 `ErrorResponse` 类型，因此在 `src/lib.rs` 的 `server` 模块声明处添加了带原因的 `expect(clippy::result_large_err)`；`src/server.rs` 文件保持不变。上述调整后，全部测试矩阵和兼容性测试已重新通过。

本次未修改 RVC、GSV 仓库，未实现 HTTP 服务器或路由，未提交、未推送。用户原有的 `.gitignore` 修改已保留；验证工程和日志均位于已忽略的 `temp/lan-v1/` 中。
