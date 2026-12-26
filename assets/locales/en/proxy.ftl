proxy-invalid-endpoint = Enter the proxy address as host:port or [IPv6]:port.
proxy-invalid-username = Check the proxy username. HTTP usernames cannot contain a colon.
proxy-unexpected-credential = Remove the password or enter a proxy username.
proxy-invalid-password = Check the proxy password. SOCKS5 passwords must be 1–255 bytes.
proxy-auth-failed = Proxy authentication failed. Check the username, password and authentication method.
proxy-timeout = The proxy connection timed out.
proxy-transport = Could not connect to the proxy. { $reason }
proxy-tls = Could not establish a secure connection to the HTTPS proxy. Check its certificate and address.
proxy-response = The proxy returned an invalid or incomplete response. Check the proxy protocol.
proxy-http-status =
    { $status ->
        [403] The proxy denied access to this destination (HTTP 403).
        [407] The proxy requires authentication (HTTP 407). Check the username and password. RustTerm supports Basic authentication.
        [502] The proxy could not establish the upstream connection (HTTP 502).
        [504] The proxy timed out waiting for the destination (HTTP 504).
       *[other] The proxy refused the tunnel (HTTP { $status }).
    }
proxy-socks-status =
    { $status ->
        [1] The SOCKS5 server reported a general failure.
        [2] The SOCKS5 proxy denied access to this destination.
        [3] The SOCKS5 proxy cannot reach the destination network.
        [4] The SOCKS5 proxy cannot reach the destination host.
        [5] The destination refused the connection through SOCKS5.
        [6] The SOCKS5 proxy reported an expired packet lifetime (TTL).
        [7] The SOCKS5 proxy does not support CONNECT.
        [8] The SOCKS5 proxy does not support this address type.
       *[other] The SOCKS5 proxy refused the tunnel (reply { $status }).
    }
