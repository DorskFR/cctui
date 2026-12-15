# Browser sign-in behind Cloudflare Access

Create a Cloudflare Access **self-hosted** application for the cctui web
origin, such as `https://cctui.example.com`. Protect the SPA and its same-origin
`/api/v1` and WebSocket requests with an Access Allow policy. Enable one-time
PIN if you want users to sign in by email. Copy the application audience
(**AUD**) from the Access application settings.

Point the Cloudflare Tunnel at the UI reverse proxy and keep the origin
private. The proxy must forward the `Cf-Access-Jwt-Assertion` header and the
browser cookies to the API. As with other HTTPS deployments, set
`CCTUI_EXTERNAL_URL` to the public HTTPS URL and include that origin in
`CCTUI_ALLOWED_ORIGINS`. Serve the UI and its browser API from the same
origin. [Cloudflare's application JWT documentation][jwt] describes the
assertion and signing key endpoint.

## Configure the cctui server

| Variable                      | Value                                                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `CCTUI_CF_ACCESS_TEAM_DOMAIN` | Access team hostname, e.g. `example.cloudflareaccess.com`, without a scheme, port or path.                                            |
| `CCTUI_CF_ACCESS_AUD`         | One or more Access application AUD values, comma-separated. Use only audiences whose policies should authorize cctui browser sign-in. |
| `CCTUI_CF_ACCESS_USERS`       | Comma-separated `email=user-uuid` entries. Emails are matched case-insensitively. Map each address at most once.                      |
| `CCTUI_CF_ACCESS_ONLY`        | Set to `true` to hide the browser token form. Defaults to `false`.                                                                    |

With both team domain and audience unset, the Access endpoint is disabled and
the browser offers its existing sign-in options. Incomplete configuration
fails at startup. The [local Compose example](../deploy/local/docker-compose.yaml)
shows where to pass the variables.

As a cctui administrator, find existing user UUIDs with
`GET /api/v1/admin/users`. To create a user, send `{"name":"Alice"}` to
`POST /api/v1/admin/users` with an administrator's bearer credential and use
the returned `id`. Set the mapping in the server's environment and recreate or
restart the server with the updated environment. For example, a Compose
deployment can set this value in its `.env` and pass it through under the
server's `environment`:

```dotenv
CCTUI_CF_ACCESS_USERS=alice@example.com=5a8b26a4-77a1-4d61-9a9c-9a31284a6509
```

A successful Access sign-in opens a scoped cctui session on the mapped account.
The session expires with the assertion, allowing 15 seconds of clock skew.
Unknown, disabled and revoked accounts receive HTTP 403. No account is created
automatically. To cut off existing sessions immediately, disable or revoke the
cctui account as well as removing the mapping or Access permission.

## Browser behavior and machine clients

Without a valid cctui cookie, the browser attempts the Access exchange before
rendering any sign-in form. If sign-in succeeds, cctui opens directly. If it
fails, the browser explains the error and offers a retry. With
`CCTUI_CF_ACCESS_ONLY=false` the token and configured passkey options remain
available after a failure. With `true`, the token field is hidden and enrolled
passkeys remain available. When signing out of a Cloudflare Access session,
cctui revokes the browser key and sends the browser to
`/cdn-cgi/access/logout` on the application origin.

The setting affects the browser UI. Bearer authentication, passkeys, gateway
auth and daemon/WebSocket protocols continue to work. A Cloudflare Access
policy still applies to every request arriving on its protected origin.
Point non-browser clients at a private origin that can reach the cctui API and
gateway with their existing cctui credentials.

[jwt]: https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/
