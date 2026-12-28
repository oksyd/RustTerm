rdp-16-bit = 16 位

rdp-32-bit = 32 位

rdp-a-source-file-changed-during-transfer-copy-and-paste-again = 源文件在传输期间发生变化，请重新复制粘贴

rdp-add-rdp-connection = 添加 RDP 连接…

rdp-advanced-rdp-settings = RDP 高级设置

rdp-allow-copying-files-between-this-computer-and-the-remote-desktop = 允许在本机与远程桌面之间复制文件

rdp-allow-lossy-bitmap-compression = 允许有损位图压缩

rdp-allow-remote-applications-to-use-the-local-microphone = 允许远程应用使用本机麦克风

rdp-automatic = 自动

rdp-cancel-connection = 取消连接

rdp-cancel-file-transfer = 取消文件传输

rdp-cannot-borrow-wayland-surface = 无法访问原生 Wayland 窗口

rdp-cannot-request-keyboard-capture = 无法请求 Wayland 键盘控制

rdp-changing-the-host-or-port-clears-saved-certificate-trust = 更改主机或端口会清除已保存的证书信任。

rdp-choose-a-directory-to-share-with-windows = 选择要与 Windows 共享的目录

rdp-clarity = 清晰优先

rdp-clear-certificate-trust = 清除证书信任

rdp-click-the-remote-desktop-to-take-control = 首次单击仅接管控制，不会点击远程桌面上的内容。
rdp-resume-on-left-press = 不按修饰键时，首次左键单击或拖动会直接操作远程桌面。

rdp-clipboard-text-cannot-contain-nul-characters = 剪贴板文本不能包含 NUL 字符

rdp-clipboard-text-is-limited-to-1-mib = 剪贴板文本不能超过 1 MiB

rdp-color-depth = 色深

rdp-compress-rdp-traffic = 压缩 RDP 数据

rdp-confirm-the-server-certificate-to-continue = 确认服务器证书后继续连接

rdp-connection = 连接

rdp-remote-keyboard-locks = 远程键盘锁定状态
rdp-redirect-time-zone = 与远程桌面共享本机时区
rdp-remote-ime = 远程输入法
rdp-ime-native = 本地语言模式
rdp-ime-alphanumeric = 字母数字模式
rdp-keyboard-locks-off = 全部关闭

rdp-network-keepalive-seconds = 网络保活（秒，0 关闭）
rdp-network-keepalive-help = 默认 30 秒。TCP 探测帮助维持空闲网络连接并检测连接失效，不阻止远端息屏、锁屏、休眠或服务器的会话时限。保存后重新连接生效。
rdp-keepalive-invalid = 网络保活间隔须为 1–3600 秒，设为 0 可关闭。
rdp-prevent-idle = 保持远端桌面唤醒
rdp-prevent-idle-help = 空闲 30 秒后轻移远端鼠标并立即归位，防止因空闲而息屏或锁屏。切换标签后仍生效；按住按键、拖拽或锁定 RustTerm 时暂停。保存后重新连接生效，无法解锁已锁定的桌面。

rdp-connection-information = 连接信息
rdp-toolbar-metrics-help = 网络往返延迟和桌面帧率 · 单击查看连接信息

rdp-shortcuts-control = 单击远程桌面接管键盘
rdp-shortcuts-bar = 全屏连接栏
rdp-shortcuts-move = 切换按钮
rdp-shortcuts-open-menu = 展开菜单
rdp-shortcuts-return = 返回远程桌面
rdp-shortcuts-clipboard = 剪贴板
rdp-shortcuts-linux-copy = 在 Linux 终端中复制
rdp-shortcuts-linux-paste = 在 Linux 终端中粘贴

rdp-control-release-help = 点击远程桌面取得键盘控制权。窗口和全屏模式下，Alt+Tab 都切换远程应用。单独按下 Ctrl 和左 Alt，再松开两键返回本机。右 Alt（AltGr）可用于输入字符。

rdp-controlling-remote-desktop-ctrl-alt-releases = 正在控制远程桌面 · Ctrl+Alt 释放

rdp-move-connection-bar = 左右拖动连接栏
rdp-switch-or-move-bar = 单击切换远程桌面，拖动可移动连接栏
rdp-switch-other-window = 其他窗口
rdp-switch-confirm = 等待确认
rdp-switch-reconnecting = 正在重连
rdp-switch-waiting = 等待重连
rdp-switch-paused = 重连暂停

rdp-copy-from-remote = 复制远程内容

rdp-could-not-connect-to-the-rdp-server = 无法连接 RDP 服务器

rdp-connection-failed = RDP 连接失败
rdp-stage-resolve = 解析服务器地址
rdp-stage-connect = 连接服务器端口
rdp-stage-ssh-tunnel = SSH 隧道
rdp-stage-socket-setup = 设置网络连接
rdp-stage-negotiation = 协商 RDP 连接
rdp-stage-tls = 建立安全连接
rdp-stage-authentication = 身份认证
rdp-stage-session-setup = 初始化远程桌面
rdp-stage-session = 传输会话数据
rdp-stage-multitransport = 传输辅助通道数据
rdp-failure-name-resolution = 无法解析服务器地址
rdp-failure-refused = 连接被拒绝
rdp-failure-reset = 连接被重置
rdp-failure-closed = 对端已关闭连接
rdp-failure-timed-out = 操作超时
rdp-failure-unreachable = 网络或目标地址不可达
rdp-failure-permission-denied = 系统拒绝网络访问
rdp-failure-other = 发生网络读写错误
rdp-server-security-incompatible = 服务器的 RDP 安全要求与此连接不兼容
rdp-server-certificate-unavailable = 服务器没有有效的身份认证证书
rdp-server-client-certificate-required = 服务器要求客户端证书身份认证
rdp-server-entra-required = 服务器要求 Microsoft Entra ID 身份认证
rdp-server-negotiation-rejected = 服务器拒绝了 RDP 安全协商
rdp-server-admin-disconnected = 管理员已断开远程会话
rdp-server-admin-logged-off = 管理员已注销远程会话
rdp-server-idle-timeout = 会话空闲时间达到服务器限制，连接已断开
rdp-server-session-time-limit = 会话活动时长达到服务器限制，连接已断开
rdp-server-session-replaced = 此远程桌面会话已被另一条连接取代
rdp-server-out-of-memory = 服务器可用内存不足
rdp-server-connection-denied = 服务器拒绝了此连接
rdp-server-session-ended = 服务器已结束远程桌面会话

rdp-could-not-offer-the-remote-files-to-the-local-clipboard = 无法将远程文件放入本机剪贴板

rdp-could-not-read-a-file-for-the-remote-desktop = 无法读取要传送到远程桌面的文件

rdp-could-not-read-files-from-the-local-clipboard = 无法读取本机剪贴板

rdp-could-not-receive-files-from-the-remote-desktop = 无法接收远程桌面中的文件

rdp-custom = 自定义

rdp-depth-bit = { $depth } 位

rdp-desktop-height-pixels = 桌面高度（像素）

rdp-desktop-size = 桌面尺寸

rdp-desktop-size-is-limited-to-3840-2160-clipboard-sharing-enables = 共享剪贴板支持纯文本、富文本和图像，文件与文件夹传输可在下方单独开启。

rdp-desktop-width-pixels = 桌面宽度（像素）

rdp-display-and-performance = 显示与性能

rdp-desktop-effects = 桌面效果
rdp-effects-changed = 已修改 { $count } 项
rdp-display-quality = 显示质量
rdp-smoothness = 流畅
rdp-smoothness-description = 允许有损图像压缩以提升流畅度。实际效果取决于服务器和连接状况。

rdp-domain-optional = 域（可选）

rdp-enable-clipboard-sharing-to-copy-files = 请先启用共享剪贴板，再复制文件。

rdp-equal-sized-virtual-monitors-arranged-horizontally-combined-width-cannot = 等尺寸屏幕水平排列，总宽度不超过 32,766 像素。

rdp-exclusive-keyboard-control-is-unavailable-ordinary-input-goes-to-the = 当前无法独占键盘。普通输入发送到远程桌面，Super（Win）键由本机处理。

rdp-exclusive-keyboard-control-requires-a-native-wayland-session = 独占键盘控制需要原生 Wayland 会话。

rdp-file-clipboard-is-unavailable-in-this-desktop-session = 当前桌面会话不支持文件剪贴板
rdp-auxiliary-clipboard-unavailable = 此显示器的剪贴板需要 XWayland。请在 RustTerm 主窗口中复制或粘贴。

rdp-file-clipboard-is-unavailable-use-send-files-instead = 当前无法读取文件剪贴板，请使用“发送文件或文件夹…”

rdp-file-paste-was-cancelled = 文件粘贴已取消

rdp-file-range-timeout = 等待远程桌面返回文件字节偏移 { $offset } 处的数据超时。

rdp-file-range-unavailable = 远程桌面在文件的字节偏移 { $offset } 处未返回有效数据。

rdp-fit = 适应窗口

rdp-fixed-resolution = 固定分辨率

rdp-follow-window = 跟随窗口

rdp-fps-fps-maximum = 最高 { $fps } FPS

rdp-invalid-rdp-connection-settings = RDP 连接设置无效

rdp-invalid-wayland-surface = 原生 Wayland 窗口无效

rdp-keyboard-capture-already-requested = 此窗口已请求键盘控制

rdp-limits-local-presentation-the-remote-server-controls-its-own-update = 自动模式跟随显示器刷新率，远端帧率由服务器决定。

rdp-local-refresh-limit = 本地刷新上限

rdp-local-resources = 本地资源

rdp-lower-bandwidth = 节省带宽

rdp-matches-local-display-scaling-when-connecting = 连接时采用本地显示器的缩放比例。

rdp-microphone-access-is-off-by-default-it-can-be-paused = 默认关闭。在远程桌面菜单中暂停后，同一标签重连时仍保持暂停。RustTerm 锁定时停止采集。

rdp-mute-remote-audio = 静音远程声音

rdp-native-display-not-wayland = 当前显示会话不是 Wayland

rdp-native-window-not-wayland = 当前窗口不是 Wayland 窗口

rdp-negotiated-color-depth = 协商色深

rdp-negotiating-a-secure-remote-desktop-connection = 正在协商安全的远程桌面连接…

rdp-not-enough-local-disk-space-to-receive-the-remote-files = 本机磁盘空间不足，无法接收远程文件

rdp-only-local-files-can-be-pasted-into-the-remote-desktop = 只能将本地文件粘贴到远程桌面

rdp-paste-cancelled-because-focus-or-input-changed-try-again = 粘贴因焦点或输入操作改变而取消，请重试

rdp-paste-shortcut-sent-to-the-remote-desktop = 已向远程桌面发送粘贴快捷键

rdp-pause-microphone = 暂停麦克风

rdp-audio-playback = 声音播放

rdp-rdp-authentication-failed = RDP 身份验证失败
rdp-credssp-server-error = RDP 服务器返回了 CredSSP 身份验证错误
rdp-credssp-negotiation-rejected = RDP 服务器在验证密码前拒绝了 NTLM 协商
rdp-credentials-rejected = RDP 登录失败。请核对该端口对应的远程桌面服务的用户名、域和密码
rdp-credssp-client-error = RDP 客户端未能完成 CredSSP 身份验证
rdp-authorization-denied = 服务器拒绝了此账户的远程桌面访问权限

rdp-rdp-certificate-fingerprint-must-contain-exactly-64-hexadecimal-characters = RDP 证书指纹必须恰好包含 64 个十六进制字符

rdp-color-depth-invalid = 请选择 8、15、16、24 或 32 位色深。

rdp-rdp-connection-timeout-must-be-between-1-and-600-seconds = RDP 连接超时必须在 1 到 600 秒之间

rdp-rdp-desktop-scaling-must-be-between-100-and-500 = RDP 桌面缩放必须在 100% 到 500% 之间

rdp-rdp-domain = RDP 域

rdp-rdp-exceeded-the-frame-message-or-clipboard-size-limit = RDP 超过画面、消息或剪贴板大小限制

rdp-rdp-input-is-temporarily-busy-please-retry = RDP 输入暂时繁忙，请稍后重试

rdp-rdp-is-disconnected = RDP 已断开连接

rdp-rdp-keyboard-shortcuts = RDP 键盘快捷键

rdp-rdp-local-refresh-limit-must-be-30-or-60-fps = RDP 本地刷新上限请选择自动、30 FPS 或 60 FPS

rdp-rdp-password = RDP 密码

rdp-rdp-port-must-be-between-1-and-65535 = RDP 端口必须在 1 到 65535 之间

rdp-rdp-requires-network-level-authentication-nla = RDP 要求网络级别身份验证（NLA）

rdp-remote-app-resolution-limits = RemoteApp 桌面的宽度须为 320–3840 像素，高度须为 200–2160 像素。

rdp-rdp-returned-an-invalid-or-unsupported-protocol-message = RDP 返回了无效或不支持的协议消息

rdp-rdp-tls-verification-or-handshake-failed = RDP TLS 证书验证或握手失败

rdp-rdp-username = RDP 用户名

rdp-rdp-uses-tls-and-network-level-authentication-nla-credentials-are = RDP 使用 TLS 和网络级别身份验证（NLA）。只有在服务器证书通过验证或获得明确信任后，才会发送凭据。

rdp-read-and-write = 读写

rdp-reading-files-from-the-local-clipboard = 正在读取本机剪贴板…

rdp-reading-the-local-file-clipboard-timed-out = 读取本机剪贴板超时

rdp-received-file-count = { $files } 个文件已就绪，可在本机文件管理器中粘贴

rdp-receiving-file-count = 正在接收 { $files } 个文件 · { $received } / { $total }

rdp-release-control-first-ctrl-shift-wheel-pans-at-100-add = 按 Ctrl+Alt 释放控制后，用滚轮或双指滑动平移桌面。Shift+滚轮横向平移。仅宽度超出窗口时，直接滚动即可横移。

rdp-release-held-keys-then-click-the-remote-desktop-to-take = 请先松开按键，再点击远程桌面取得控制权。

rdp-remote-audio-could-not-be-played-on-this-computer = 无法在本机播放远程声音

rdp-remote-clipboard-confirmed-press-ctrl-v-in-the-remote-desktop = 远程剪贴板已确认，请在远程桌面按 Ctrl+V 粘贴

rdp-fetching-remote-clipboard = 正在获取远程剪贴板内容…

rdp-remote-desktop-actions = 远程桌面操作

rdp-remote-desktop-scaling = 远程桌面缩放

rdp-remote-resolution = 远程分辨率

rdp-remote-text-copied-to-the-local-clipboard = 远程文本已复制到本机剪贴板

rdp-remove-shared-directory = 移除共享目录

rdp-requested-desktop-scale = 请求的远程缩放

rdp-system-shortcuts-pending = 正在申请接管系统快捷键… · Ctrl+Alt 释放

rdp-resize-desktop-with-window = 随窗口调整桌面分辨率

rdp-resolution = 分辨率

rdp-resolution-per-monitor = 单屏分辨率

rdp-resume-microphone = 恢复麦克风

rdp-saved-changes-apply-to-the-next-connection-the-current-session = 保存的设置在下次连接时生效，当前会话不会断开。

rdp-saved-scaling = 已保存的缩放

rdp-saving-removes-the-trusted-certificate-the-next-connection-will-verify = 保存后将移除已信任的证书，下次连接时会重新验证证书。

rdp-scale-100-percent = 100%

rdp-scale-desktop-to-fit-the-pane = 缩放远程桌面以适应当前分区

rdp-select-up-to-256-regular-files-with-distinct-windows-compatible = 最多选择 256 个普通文件，文件名须符合 Windows 规则且不能重名

rdp-send-clipboard = 发送剪贴板

rdp-send-ctrl-alt-del = 发送 Ctrl+Alt+Del

rdp-send-files = 发送文件或文件夹…
rdp-session-folders = 共享文件夹
rdp-share-session-folder = 临时共享文件夹（只读）…
rdp-stop-sharing = 停止共享 { $name }

rdp-sent-file-count = { $files } 个文件 · 已发送 { $size }

rdp-server-certificates-are-verified-an-untrusted-certificate-requires-your = 连接时会验证服务器证书，未信任的证书需要您明确批准。

rdp-server-host-port-certificate-sha-256-fingerprint-verify-this-fingerprint =
    服务器：{ $host }:{ $port }
    证书 SHA-256：{ $fingerprint }

    请先与管理员核对证书指纹，再继续连接。尚未发送您的凭据。

rdp-share-at-most-16-local-directories = 最多共享 16 个本机目录。

rdp-share-clipboard = 共享剪贴板

rdp-share-local-directory = 共享本机目录…

rdp-shared-clipboard-is-disabled-for-this-connection = 当前连接未启用共享剪贴板

rdp-shared-directories-appear-under-this-pc-in-windows = 共享目录显示在 Windows 的“此电脑”中。

rdp-shared-directories-appear-under-this-pc-in-windows-only-selected = 共享目录会显示在 Windows 的“此电脑”中。仅共享所选目录，不访问符号链接。

rdp-shared-directory = 共享目录

rdp-shared-directory-names-must-be-distinct-1-7-ascii-letters = 共享名称须唯一，使用 1–7 个英文字母、数字或下划线，目录须为本机绝对路径。

rdp-size-applies-to-each-monitor-multiple-monitors-use-an-even = 尺寸适用于每台显示器。多台显示器水平排列，保持配置的分辨率；每台宽度须为偶数，桌面总宽度不得超过 8192 像素。

rdp-system-shortcuts-stay-local-ctrl-alt-releases = 系统快捷键由本机处理 · Ctrl+Alt 释放

rdp-text-and-files = 文本、图像与文件

rdp-text-only = 文本与图像

rdp-the-clipboard-changed-while-reading-files-copy-and-paste-again = 读取期间剪贴板已变化，请重新复制粘贴

rdp-the-clipboard-contains-an-invalid-file-list = 剪贴板内容无效或不受支持

rdp-the-clipboard-file-list-is-too-large-select-fewer-files = 剪贴板内容过大，请复制较小的图片或减少所选文件

rdp-the-desktop-did-not-grant-exclusive-keyboard-control = 桌面系统未授予独占键盘控制。

rdp-the-desktop-released-keyboard-control-click-the-remote-desktop-to = 桌面系统已释放键盘控制。再次点击远程桌面可重新申请控制。

rdp-the-downloaded-file-list-is-invalid = 接收的文件列表无效

rdp-the-local-clipboard-changed-copy-the-remote-files-again = 本机剪贴板已变化，请重新复制远程文件

rdp-the-local-clipboard-contains-no-text = 本机剪贴板中没有支持的内容

rdp-the-local-microphone-could-not-be-opened-for-this-remote = 无法为此远程桌面打开本机麦克风

rdp-the-rdp-background-runtime-could-not-start = 无法启动 RDP 后台运行时

rdp-the-rdp-certificate-was-rejected-credentials-were-not-sent = RDP 证书已拒绝；未发送凭据

rdp-the-rdp-connection-changed-while-confirming-its-certificate-trust-was = 确认 RDP 证书期间连接配置发生了变化。此次信任仅对当前连接有效。

rdp-the-rdp-message-queue-is-full-reconnect-to-continue = RDP 消息队列已满；请重新连接后继续

rdp-the-rdp-operation-timed-out = RDP 操作超时

rdp-the-rdp-server-certificate-has-changed-server-host-port-saved =
    RDP 服务器证书已变更。
    服务器：{ $host }:{ $port }
    已保存的 SHA-256：{ $previous }
    当前 SHA-256：{ $fingerprint }

    请先与管理员核对新指纹，再继续连接。尚未发送您的凭据。

rdp-the-rdp-server-returned-an-error = RDP 服务器返回错误

rdp-the-remote-clipboard-has-no-text-available = 远程剪贴板中没有支持的内容

rdp-the-remote-clipboard-is-not-ready-try-pasting-again = 远程剪贴板尚未就绪，请重试粘贴

rdp-the-remote-desktop-connection-could-not-be-established = 无法建立远程桌面连接

rdp-the-remote-desktop-connection-is-closed = 远程桌面连接已关闭

rdp-this-rdp-capability-is-not-supported-yet = 暂不支持此 RDP 协议能力

rdp-trust-once = 仅信任本次

rdp-trusted-certificate-sha-256 = 已信任证书 SHA-256

rdp-desktop-layout-limits = 每台显示器为 320 × 200 至 8192 × 8192 像素，可横排 1–16 台。桌面单边最多 32,766 像素，总计不超过 33,554,432 像素。多屏时宽度须为偶数。

rdp-use-copy-instead-of-cut-to-send-files-to-the = 发送文件到远程桌面时请使用“复制”，而非“剪切”

rdp-verify-rdp-server-certificate = 验证 RDP 服务器证书

rdp-verify-server-certificate = 验证服务器证书

rdp-virtual-monitor-count = 虚拟屏幕数量

rdp-virtual-monitors = 虚拟多屏

rdp-waiting-for-remote-clipboard-confirmation = 正在等待远程剪贴板确认…

rdp-waiting-for-the-first-desktop-frame = 正在等待首个桌面画面…

rdp-zoom-pane-ctrl-shift-enter = 放大或还原分区 · Ctrl+Shift+Enter

rdp-remote-app-mode = 会话类型

rdp-remote-app-desktop = 完整桌面

rdp-remote-app = RemoteApp

rdp-remote-app-program = 应用别名或路径

rdp-remote-app-arguments = 启动参数（可选）

rdp-remote-app-directory = 工作目录（可选）

rdp-remote-app-hint = 输入服务器已发布的应用，例如 ||notepad。应用将在独立窗口中打开。

rdp-remote-app-invalid-parameters = 请输入应用别名或路径（最多 260 个 UTF-16 单元）。工作目录最多 260 个，参数最多 8000 个；不允许控制字符。

rdp-remote-app-waiting = 正在等待远程应用启动…

rdp-remote-app-windows = 远程应用窗口

rdp-remote-app-launch-failed = RemoteApp 启动失败（结果码 { $result }，状态码 { $status }）。请检查发布的应用别名及服务器权限。

rdp-remote-app-suspended = 远程应用桌面暂不可用或已锁定。

rdp-remote-app-window-failed = 无法创建本地应用窗口。

rdp-remote-app-no-windows = 应用当前没有可见窗口。关闭此连接可结束会话。

rdp-display-dynamic = 远程分辨率跟随窗口

rdp-display-fit = 本地缩放适应窗口

rdp-display-current = 远程 { $width } × { $height } · 本地缩放 { $scale }%

rdp-display-waiting = 已请求调整分辨率 · 等待服务端
rdp-display-adjusting = 正在匹配窗口
rdp-display-matched = 已匹配窗口
rdp-display-unanswered = 服务端未调整分辨率 · 本地缩放中
rdp-display-limited = 超出服务端显示限制 · 请缩小窗口
rdp-display-local-scaling = 显示控制尚不可用 · 本地缩放中
rdp-display-scaled-short = 显示：本地缩放
rdp-display-retry = 重新匹配窗口

rdp-relative-mouse = 相对鼠标模式
rdp-relative-mouse-help = 点击远程桌面捕获鼠标，按 Ctrl+Alt 释放。
rdp-relative-mouse-failed = 无法捕获鼠标，已关闭相对鼠标模式。
rdp-display-dynamic-help = 请求远程分辨率匹配当前窗口，需要服务端支持显示控制。
rdp-display-monitors-help = 使用连接中选定的显示器，默认使用全部本机显示器。连接期间自动跟随显示器变化。
rdp-display-virtual-help = 恢复此连接保存的虚拟显示器布局。
rdp-display-layout-declined = 远程桌面未应用此显示器布局，会话仍保持连接。

rdp-clipboard-send-direction = 本地 → 远程

rdp-clipboard-receive-direction = 远程 → 本地

rdp-clipboard-content = 剪贴板

rdp-clipboard-text = 文本

rdp-clipboard-image = 图片
rdp-clipboard-paste-queue-full = 粘贴队列已满，请等待剪贴板确认。

rdp-clipboard-waiting-for-file-read = 远程剪贴板已就绪，等待远端读取文件…
rdp-clipboard-no-file-request = 远端尚未请求文件，可尝试在远程文件管理器中粘贴。
rdp-clipboard-not-read-yet = 远端尚未请求文件。
rdp-clipboard-share-instead = 临时只读共享…
rdp-clipboard-reading-file = 远端正在读取文件内容…
rdp-clipboard-local-reading = 正在从远程桌面接收文件…
rdp-clipboard-files = 文件

rdp-clipboard-unavailable-detail = 远程剪贴板数据不可用，可能为空、格式不支持或被服务端拒绝。

rdp-keyboard-local = 单击接管
rdp-keyboard-suspended = 左键直接操作

rdp-keyboard-remote = 远程 · Ctrl+Alt 释放

rdp-keyboard-limited = 受限 · Ctrl+Alt 释放

rdp-quality-timing = 平均 { $mean } ms · 最大 { $max } ms

rdp-quality-sample-age = 最近采样

rdp-quality-seconds-ago = { $seconds } 秒前

rdp-quality-server-updates = 服务端画面更新 / 秒

rdp-quality-input-queue = 输入排队

rdp-quality-write-queue = 发送排队

rdp-quality-processing = 协议与图形处理

rdp-quality-paint = CPU 绘制

rdp-quality-frame-age = 帧发布 → CPU 绘制

rdp-quality-note = 指标说明

rdp-quality-network-rtt = 平均往返延迟 · RDP 主连接
rdp-quality-ssh-rtt = SSH 隧道往返延迟 · 到跳板机
rdp-quality-ssh-waiting = SSH 等待响应 · { $seconds } 秒
rdp-quality-rtt-not-reported = 尚未收到服务端的 RTT 报告
rdp-quality-rtt-last-report = 上次 { $rtt } · { $seconds } 秒前
rdp-quality-waiting-for-frame = 等待首帧画面
rdp-quality-waiting-for-frame-short = 等待画面

rdp-quality-desktop-fps = 最近 1 秒绘制的桌面帧数

rdp-quality-frame-p95 = 帧间隔 P95 · 最近 10 秒

rdp-quality-frame-max = 最长帧间隔 · 最近 10 秒

rdp-quality-desktop-explanation = RTT 由服务端上报，30 秒后过期。FPS 只统计客户端绘制的新桌面画面，桌面静止时可为 0。帧间隔包含画面更新之间的停顿。— 表示暂无有效样本。

rdp-quality-explanation = 静止桌面的低更新率正常。这些数值是本地 CPU 或队列耗时，不是网络往返或 GPU 呈现延迟。— 表示没有采样。

rdp-clipboard-enabled = 此连接已启用共享剪贴板

rdp-display-auto-short = 显示：自动

rdp-display-fit-short = 显示：适应

rdp-display-actual-short = 显示：100%

rdp-previous-desktop-read-only = 上次的远程画面 · 只读

rdp-pin-connection-bar = 固定连接栏

rdp-show-connection-bar = 展开连接栏

rdp-show-toolbar-metrics = 在连接栏显示延迟和帧率

rdp-unpin-connection-bar = 取消固定连接栏

rdp-release-keyboard-control = 释放键盘 · Ctrl+Alt

rdp-mute-background-audio = 远程桌面切到后台时静音

rdp-local-monitors-invalid = 请选择相邻且已连接的显示器；会话最大宽高为 8192 × 8192，总像素上限为 3200 万。

rdp-local-monitors = 本机显示器
rdp-all-displays = 全部显示器
rdp-local-monitors-help = 按顺序选择相邻显示器，首先选中的为远程主屏。进入全屏后按各屏幕的原生分辨率显示。

rdp-primary-display = 主屏

rdp-local-monitors-unavailable = 所选显示器不可用，或远程桌面的分辨率已变化。请检查显示器或切换为跟随窗口。

rdp-local-monitors-wayland-help = 在副屏全屏时，按 Ctrl+Alt+Break 可返回工作区。

rdp-gateway = RD 网关（主机或主机:端口）

rdp-broker-targets = 信任的 RDS 主机（用逗号分隔）

rdp-gateway-help = 请只填写允许接收桌面凭据的会话主机。

rdp-gateway-invalid = 请输入不含路径的 HTTPS 网关，并关闭 SSH 隧道、VPN 和代理。

rdp-broker-invalid = 最多输入 64 个主机名或 IP 地址，不能包含端口或通配符。

rdp-persistent-bitmap-cache = 在本机加密保存图像缓存供重连使用

rdp-camera = 共享摄像头
rdp-camera-source = 摄像头
rdp-camera-default = 默认设备
rdp-camera-invalid = 摄像头标识无效，请重新选择设备。
rdp-camera-missing = 部分选中的摄像头不可用。
rdp-camera-empty = 未找到可用的摄像头，请检查设备及访问权限。
rdp-license-store = 无法读取本机 RDS 许可证，请检查系统凭据库和本地状态目录权限。
rdp-license-write = 本次 RDS 许可证已生效，但未能保存到本机。请检查磁盘空间和目录权限。

rdp-printer = 共享打印机

rdp-smart-card = 共享智能卡读卡器

rdp-webauthn = 通行密钥与安全密钥（WebAuthn）

rdp-usb-device = USB 设备（VID:PID）

rdp-serial-port = 串口

rdp-usb-invalid = 请输入不重复的 VID:PID，例如 1234:abcd，多台设备用逗号分隔。

rdp-serial-invalid = 请输入不重复的 COM、ttyUSB、ttyACM 或 ttyS 端口，用逗号分隔。

rdp-devices-help = 多个设备用逗号分隔，留空关闭。例如 COM3、/dev/ttyUSB0、LPT1、/dev/lp0。共享可能中断本机使用，解锁后需重连以恢复共享。

rdp-device-unavailable = 本地设备不可用，请检查设备及访问权限
rdp-share-limit = 共享目录数量已达上限，请先移除一个。
rdp-desktop-required = 请先连接远程桌面。
rdp-control-required = 请先让远程桌面接管键鼠。
rdp-enable-clipboard-files = 请在连接设置中开启剪贴板共享和文件传输。
rdp-enable-output = 请在连接设置中开启远程音频播放。
rdp-enable-input = 请在连接设置中开启麦克风重定向。
rdp-relative-unavailable = 当前会话不支持相对鼠标输入。
rdp-display-unavailable = 当前会话暂时无法调整显示布局。
rdp-no-files-in-progress = 当前没有进行中的文件传输。
rdp-staged-files = RDP 剪贴板暂存 · { $size }
rdp-staged-clean = 清理旧副本
rdp-staged-confirm = 最多可清理 { $size } 的旧副本。请先确认文件管理器已完成复制。当前剪贴板中的文件会保留。
rdp-staged-current = 这些文件仍在剪贴板中，复制其他内容后即可清理。
rdp-staged-failed = 部分暂存文件未能清理，请在复制完成后重试。
rdp-sharing-unavailable = 当前会话无法使用共享文件夹。

rdp-logon-busy = 会话 { $id } 正忙，请查看远程登录屏幕。

rdp-logon-refused = 会话 { $id } 拒绝了断开请求。

rdp-logon-permission = 无权加入会话 { $id }。

rdp-logon-contention = 其他用户正在使用会话 { $id }。

rdp-logon-reconnect = 请在远程屏幕选择如何重新连接会话 { $id }。

rdp-logon-terminating = 会话 { $id } 正在结束。

rdp-logon-denied = 服务器拒绝登录。

rdp-logon-credentials = 请在远程登录屏幕核对凭据（{ $status }）。

rdp-logon-change = 请在远程登录屏幕更改密码（{ $status }）。

rdp-logon-failed = 登录失败，请查看远程屏幕（{ $status }）。

rdp-logon-warning = 请查看远程登录屏幕上的警告（{ $status }）。

rdp-license-code-page-invalid = 不支持此 RDS 许可证代码页。

rdp-refresh-desktop = 刷新远程桌面

rdp-refresh-desktop-help = 画面缺失时，请求服务器重新绘制桌面。

rdp-8-bit = 8 位

rdp-15-bit = 15 位

rdp-24-bit = 24 位

rdp-local-computer = 本机

rdp-remote-computer = 远程计算机

rdp-startup-program = 启动程序

rdp-startup-invalid = 请先填写启动程序，再设置工作目录。每项最多 255 个 UTF-16 代码单元。

rdp-public-mode = 公共模式

rdp-public-mode-conflict = 公共模式不能使用已保存的 RDP 密码或持久位图缓存。

rdp-public-mode-help = 每次连接都询问桌面密码，位图仅在内存中缓存。

rdp-local-shortcuts = 快捷键留在本机 · Ctrl+Alt 释放

rdp-session-tab = 会话

rdp-admin-session = 连接到管理会话

rdp-keyboard-layout = 键盘布局

rdp-account-layout = 远程账户默认

rdp-local-layout = 跟随本机

rdp-system-keys = 系统快捷键

rdp-fullscreen-only = 仅全屏时

rdp-startup-directory = 工作目录

rdp-license-code-page = 许可证服务器代码页

rdp-license-code-page-help = 留空自动选择。仅当许可证服务器有要求时填写 ANSI 代码页。

rdp-wallpaper = 桌面背景

rdp-full-window-drag = 拖动时显示窗口内容

rdp-menu-animations = 菜单动画

rdp-window-themes = 视觉样式

rdp-cursor-shadow = 指针阴影

rdp-cursor-blink = 光标闪烁

rdp-font-smoothing = 字体平滑

rdp-file-invalid = RDP 连接文件无效或包含不支持的设置。

rdp-file-import = 导入 RDP 文件…

rdp-file-export = 导出 RDP 文件…

rdp-file-notice = 请核对服务器和启动程序。默认开启 NLA，未导入密码、证书例外和设备。指定屏幕需重选。

rdp-file-export-notice = 包含连接和启动设置，不含密码和本机设备。指定屏幕和虚拟布局按单屏导出。

rdp-file-route = RDP 文件无法保留此连接的 SSH、VPN 或代理路由。

rdp-file-read-failed = 无法打开 RDP 文件，请选择不超过 1 MiB 的普通文件。

rdp-file-extension = 请使用 .rdp 扩展名。

rdp-file-exists = 名称已被占用，请换个名称。

rdp-file-write-failed = 无法保存 RDP 文件。

rdp-fullscreen-on-connect = 连接时进入全屏

rdp-file-open = 打开

rdp-file-arguments = 打开 RDP 文件时不能同时指定 Shell 或分屏参数。

rdp-collection = 集合路由标识（loadbalanceinfo）

rdp-collection-invalid = 请输入最多 239 个可打印 ASCII 字符作为路由标识，不能使用用户名 Cookie。

rdp-authentication = 登录方式

rdp-auth-ntlm = NLA · NTLM

rdp-auth-tls = TLS · 交互登录

rdp-interactive-help = 用于不支持 NLA 的服务器。核验证书后，在远程桌面内登录。

rdp-interactive-conflict = 交互登录无法使用已保存的桌面密码或受限管理模式。

rdp-restricted-admin = 受限管理

rdp-restricted-admin-help = 要求服务器支持，不向远程桌面委派密码。

rdp-file-auth-policy = RDP 文件无法强制执行所选的登录策略。

rdp-kdc = KDC 或 HTTPS 代理

rdp-auth-kerberos = Kerberos

rdp-kdc-help = 例如 tcp://dc.example.org:88 或 https://proxy.example.org/KdcProxy。仅使用 Kerberos。

rdp-kdc-invalid = 请为 Kerberos 指定 TCP KDC 或 HTTPS KDC 代理。

rdp-kdc-failed = 无法与指定的 Kerberos KDC 完成通信。

rdp-kerberos-target = Kerberos 需要远程桌面的完整域名。

rdp-kerberos-domain = 请指定域，或使用 user@domain。

rdp-gateway-user = 网关账号（可选）

rdp-gateway-password = 网关密码

rdp-gateway-password-saved = 已保存网关密码，输入新密码可替换。

rdp-gateway-password-required = 请在连接设置中输入远程桌面网关密码。

rdp-gateway-account-invalid = 请检查网关地址和账号。公共模式不能保存密码。

rdp-gateway-password-for = 网关密码（{ $user }）

rdp-gateway-credentials-help = 账号留空时使用桌面凭据。使用独立账号时，密码可在连接时输入。

rdp-gateway-mode = 网关模式

rdp-kerberos-gateway = 请为 Kerberos 指定网关的完整域名和域账号。

rdp-auth-card = 智能卡

rdp-card-pin = 智能卡 PIN

rdp-card-pin-help = PIN 仅用于本次登录。需要启用智能卡重定向。

rdp-card-certificate = 登录证书

rdp-card-select = 请在本机选择登录证书。

rdp-card-missing = 未找到匹配的证书。请插卡后刷新，此功能需要 OpenSC。

rdp-card-policy = 智能卡登录需要独立的网关账号，不能使用已保存的密码或受限管理模式。

rdp-card-unavailable = 所选智能卡不可用或网关策略禁止使用。

rdp-graphics-qoe = 向服务器发送帧耗时（QoE）

rdp-remote-app-notifications = 通知区域

rdp-remote-app-notification = 应用通知

rdp-preconnection-id = 预连接 ID（可选）

rdp-preconnection-blob = 预连接目标（可选）

rdp-preconnection-help = 仅在需要时填写会话 ID 或虚拟机标识。这些字段在 TLS 建立前发送，请勿填写密码或密钥。

rdp-preconnection-invalid = 预连接目标须为单行，且不超过 2048 个 UTF-16 单元。

rdp-preconnection-export = RDP 文件不支持导出数字预连接 ID 或多方共享设置。

rdp-sharing = 多方共享会话

rdp-sharing-requires-target = 多方共享需要使用完整桌面，并填写预连接 ID 或目标。

rdp-sharing-request = 请求控制

rdp-sharing-release = 切换为仅查看

rdp-participants = 参与者

rdp-sharing-paused = 共享已暂停

rdp-sharing-waiting = 等待共享主机

rdp-sharing-denied = 主机拒绝了权限变更

rdp-sharing-active = 可操作

rdp-sharing-view = 仅查看

rdp-parallel-port = 并口

rdp-parallel-invalid = 请输入不重复的 LPT1–LPT9、/dev/lp 或 /dev/usb/lp 设备名，用逗号分隔。

rdp-printer-invalid = 请选择最多 16 台不同的本地打印机。

rdp-printer-default = 系统默认打印机

rdp-printer-source = 打印机

rdp-printer-missing = 部分选中的打印机不可用。

rdp-printer-empty = 未找到已安装的打印机。

rdp-location = 共享本机位置

rdp-key-register = 为 { $site } 创建通行密钥？

rdp-key-sign = 登录 { $site }？

rdp-key-list = 共享 { $site } 的通行密钥名称？

rdp-key-use = 远程桌面请求使用本机认证器。仅在你主动发起操作时继续。

rdp-key-list-help = 远程桌面将收到该网站的账户名和凭据标识。

rdp-key-pin = 用于 { $site } 的安全密钥 PIN

rdp-key-pin-help = PIN 仅用于本机安全密钥验证。

rdp-portable = 共享便携设备（MTP/PTP）

rdp-portable-source = 选定设备

rdp-portable-clear = 清空选择

rdp-portable-missing = 部分设备已断开，重新连接后可共享。

rdp-portable-empty = 未找到可用设备。请解锁设备并开启文件或照片传输。

rdp-portable-invalid = 请选择 1 至 16 台便携设备，或关闭共享。

    请先向管理员核实公钥指纹。

    请先向管理员核实新的公钥指纹。

rdp-fewer-displays = 减少一台虚拟屏幕

rdp-more-displays = 增加一台虚拟屏幕

rdp-enterprise-required = 此连接需要启用 rdp-enterprise 特性的 RustTerm。

rdp-startup-options = 启动程序
rdp-routing-options = 会话路由
rdp-license-options = 许可设置
rdp-applies-on-next-connection = 下次连接生效
