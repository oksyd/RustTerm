proxy-invalid-endpoint = 请输入主机名:端口或 [IPv6]:端口格式的代理地址。
proxy-invalid-username = 请检查代理用户名。HTTP 代理用户名不能含冒号。
proxy-unexpected-credential = 请清除密码或填写代理用户名。
proxy-invalid-password = 请检查代理密码。SOCKS5 密码长度应为 1–255 字节。
proxy-auth-failed = 代理认证失败，请检查用户名、密码和认证方式。
proxy-timeout = 代理连接超时。
proxy-transport = 无法连接代理。{ $reason }
proxy-tls = 无法与 HTTPS 代理建立安全连接，请检查代理证书和地址。
proxy-response = 代理响应无效或不完整，请检查代理协议。
proxy-http-status =
    { $status ->
        [403] 代理禁止访问此目标（HTTP 403）。
        [407] 代理要求认证（HTTP 407），请检查用户名和密码。RustTerm 支持 Basic 认证。
        [502] 代理无法建立上游连接（HTTP 502）。
        [504] 代理等待目标响应超时（HTTP 504）。
       *[other] 代理拒绝建立隧道（HTTP { $status }）。
    }
proxy-socks-status =
    { $status ->
        [1] SOCKS5 代理服务发生内部错误。
        [2] SOCKS5 代理禁止访问此目标。
        [3] SOCKS5 代理无法到达目标网络。
        [4] SOCKS5 代理无法到达目标主机。
        [5] 目标拒绝了来自 SOCKS5 代理的连接。
        [6] SOCKS5 代理报告数据包生存时间（TTL）已耗尽。
        [7] SOCKS5 代理不支持 CONNECT 命令。
        [8] SOCKS5 代理不支持此地址类型。
       *[other] SOCKS5 代理拒绝建立隧道（响应码 { $status }）。
    }
