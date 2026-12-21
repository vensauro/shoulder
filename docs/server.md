# Running a server

Everyone connects to a server (the relay): the streamer uploads once, and it copies the stream to
each friend. Three ways to have one, from easiest for friends to cheapest:

1. [A small VPS](#1-a-small-vps-recommended) (recommended), also with [Dokploy](#dokploy)
2. [Your own PC](#2-your-own-pc---local)
3. [A home server or Raspberry Pi](#3-a-home-server--raspberry-pi)

## The server password

`SHOULDER_PASSWORD` decides **who can stream** through your server. Set it on any server the
internet can reach; without it, anyone who finds the server can use your bandwidth.

- Give it only to the people who will stream. They type it once, in the app's Settings.
- **Watching never needs it**, and it is never part of a share link.
- To limit who can watch a stream, its streamer sets a *stream password* instead
  (see [the README](../README.md#passwords)). The server never learns that one.

## 1. A small VPS (recommended)

Any Linux VPS with a public IP works (1 vCPU / 512 MB is plenty; what matters is bandwidth:
the server uploads `bitrate × viewers`, e.g. 10 Mbps × 4 friends = 40 Mbps, about 18 GB per hour).
Open **UDP 4433** in the provider's firewall.

**Docker:**

```sh
git clone <this repo> shoulder && cd shoulder
docker build -f deploy/Dockerfile -t shoulder-relay .
docker run -d --name shoulder --restart unless-stopped -p 4433:4433/udp \
  -v shoulder-data:/data -e SHOULDER_PASSWORD=pick-a-long-one \
  -e SHOULDER_PUBLIC=play.example.com shoulder-relay
```

(or put `SHOULDER_PASSWORD=...` and `SHOULDER_PUBLIC=...` in `deploy/.env` and run
`docker compose -f deploy/compose.yaml up -d --build`).

**Without Docker** (systemd): download `shoulder-server-linux-x86_64` from
[Releases](https://github.com/vensauro/shoulder/releases/latest), or build the server only
(`cargo build --release --no-default-features`, about 5 MB, no GUI or audio libraries). Copy it to
`/usr/local/bin/shoulder`, then use [`deploy/shoulder-relay.service`](../deploy/shoulder-relay.service).

Then tell friends the address (`play.example.com`, or the VPS IP). A domain is optional and no
certificate setup is needed: the app trusts the server the first time and pins its certificate,
like SSH. `SHOULDER_PASSWORD` stops strangers from going live on your server; watching only
needs a nick (plus the stream password, if any).

Browsers watching from share links use the same UDP port (WebTransport, HTTP/3): nothing more
to open. Their certificates are kept in the data folder's `web/`, next to the server's own.

**Can a proxy hide the server's address?** Not for this. Everyone watching connects straight to
the server over UDP (QUIC), and Cloudflare's proxy (and similar free ones) only carries web
traffic over TCP: UDP is Spectrum, a paid plan. A domain pointed at the server, with the proxy
off (DNS only), still lets you move the server later without new links or settings for friends.
Whoever has a link can find the address either way; `SHOULDER_PASSWORD` is what keeps others
from streaming through it.

To ship the app with your server built in, so friends only ever type a nick:

```sh
SHOULDER_DEFAULT_SERVER=play.example.com cargo build --release
```

## Dokploy

**With a domain (recommended):** the relay and the browser viewer page, in one Compose service.
The page gets a normal Dokploy Domain with Let's Encrypt; the relay reads that same certificate
(read-only) and shows it to browsers on its UDP port, so share links open
`https://watch.example.com/…` and never expire.

1. DNS: an **A** record for `watch.example.com` to the server's IP. With Cloudflare, **DNS only**
   (grey cloud): the proxy can't carry UDP. Leave out an AAAA record unless the server is reachable
   over IPv6 on UDP 4433 too (browsers try IPv6 first).
2. Create a **Compose** service, source = this repository, **Compose Path** `./deploy/dokploy.yaml`.
3. **Environment**:
   ```
   SHOULDER_PASSWORD=pick-a-long-one
   SHOULDER_DOMAIN=watch.example.com
   ```
4. **Domains** → add: service `web`, host `watch.example.com`, path `/`, container port `80`,
   **HTTPS** on, certificate **Let's Encrypt**.
5. Deploy, and open **UDP 4433** in the firewall (`sudo ufw allow 4433/udp`, and the provider's panel).

Within a minute or two Traefik has the certificate and the relay logs
`Browsers get the certificate for watch.example.com from /traefik/acme.json` (it checks the file
every minute, and again when Traefik renews it). Until then browsers get short-lived certificates,
as without a domain. In the app, Settings → server: `watch.example.com`.

The relay mounts Traefik's folder (`/etc/dokploy/traefik/dynamic`) read-only to read `acme.json`.
If your Dokploy keeps it elsewhere (`docker inspect dokploy-traefik` shows its mounts), set
`TRAEFIK_DIR` to that folder in the Environment tab. The file also holds Traefik's Let's Encrypt
account key; the relay only reads the certificate for `SHOULDER_DOMAIN`.

**Without a domain**, the relay alone (links then expire after 6 to 12 days, and the page comes
from GitHub Pages). The relay speaks **UDP** on port 4433, so it does not go through Traefik or a
Domain: it gets a published port.

**Option A: Docker Compose** (repo on GitHub/GitLab/Gitea or any Git URL)

1. Create a **Compose** service, source = this repository.
2. **Compose Path**: `./deploy/compose.yaml`.
3. **Environment** tab:
   ```
   SHOULDER_PASSWORD=pick-a-long-one
   SHOULDER_PUBLIC=play.example.com
   ```
   (`SHOULDER_PUBLIC` is the IP or domain friends type; it only changes what the logs print.)
4. Deploy. Don't add a Domain. The compose file already publishes `4433:4433/udp` and keeps the
   certificate in the named volume `shoulder-data`.

**Option B: Application** (works without a Git repo: upload a zip with the **Drop** source)

1. Create an **Application**. Source: your Git repo, or **Drop** and upload a zip of the repo
   (`git archive -o shoulder.zip HEAD`).
2. **Build Type**: Dockerfile. **Dockerfile Path** `deploy/Dockerfile`, **Docker Context Path** `.`.
3. **Environment**: `SHOULDER_PASSWORD` and `SHOULDER_PUBLIC` as above.
4. **Advanced > Ports**: Published Port `4433`, Target Port `4433`, Protocol **UDP**.
5. **Advanced > Volumes**: Volume Mount, Volume Name `shoulder-data`, Mount Path `/data`.
   Without it the certificate changes on every deploy and friends get a "certificate changed" error.
6. Deploy.

Either way:

- Open **UDP 4433** in the VPS firewall (`sudo ufw allow 4433/udp`) and in the provider's
  firewall panel, if it has one. Dokploy doesn't open it for you.
- The deploy logs show `shoulder relay listening on UDP 0.0.0.0:4433` and the server address.
- Host with `shoulder host --nick you --server play.example.com --server-password pick-a-long-one`;
  friends type `play.example.com` once, then your nick.
- Pick another port if 4433 is taken: change the published port only (e.g. `5000:4433/udp`) and
  use `play.example.com:5000` everywhere.

## 2. Your own PC (`--local`)

`shoulder host --local` makes your PC the server. Friends on your network use the address it
prints. For friends elsewhere: forward **UDP 4433** on your router and use `--public <your public IP>`,
or put everyone on [Tailscale](https://tailscale.com)/ZeroTier and use `--public <your Tailscale IP>`.
Your upload is then used once per friend.

## 3. A home server / Raspberry Pi

Same as the VPS, with UDP 4433 forwarded on the router. The ARM build works the same
(`cargo build --release --no-default-features`).

