# Reddit announcement draft — NoedM

Internal notes are marked `> Note:`. Everything after `---` in section 1 is ready to paste.

## 1. Post

### Title options

1. **Recommended:** I built a small Linux download manager for Epic games because I needed a real speed limit — NoedM
2. I use Epic on Linux via Heroic, but needed a hard bandwidth cap for updates. Built this in my spare time
3. NoedM: a Heroic companion for Epic downloads with a global limiter and pause that doesn't kill the download

### Ready-to-paste body

---

**TL;DR:** NoedM is a Linux desktop download manager for Epic Games titles, built on Heroic's bundled Legendary. It adds a real global bandwidth limiter, pause/resume that doesn't kill the download, a persistent queue, and live network/disk graphs — and it's free and GPL-3.0-or-later.

My connection is slow and shared, so I needed a hard cap just for Epic downloads without throttling the whole machine. I use Heroic on Linux; its pause kills the downloader and it has no speed limiter, so updates were painful. I built this in my spare time to scratch that itch. Instead of keeping it private, I'd rather share it in case it helps someone else with the same problem.

[SCREENSHOT: downloads page]

**What it does**

- Real global bandwidth limiter: slider + numeric MB/s input, applied live mid-download, shared across all workers
- Pause/resume that does not kill the downloader (proxy gate + SIGSTOP/SIGCONT)
- Persistent queue with reorder, prioritize, and auto-start
- Live network and disk graphs with provenance labels, and delta-based progress/ETA
- History tab, verify/repair, system tray + close dialog, desktop notifications, diagnostics export

**Why not just Heroic?**

Heroic is a launcher; NoedM is only a download manager. Heroic handles login, library, and launching well, and I still use it for those. What I wanted was download control Heroic doesn't offer: a hard cap, a queue I can rearrange, and pause that actually pauses. NoedM detects your existing Heroic install and reuses its Legendary (0.21.1) and login — you manage downloads here, then launch from Heroic as usual.

**How the limiter works**

NoedM runs a local CONNECT proxy with a token bucket and routes Legendary's traffic through it; no root and no MITM. The cap is global across all workers, you can change it while a download is running, and Legendary still does all the Epic traffic itself.

[SCREENSHOT: limiter mid-download]

**Honest limitations**

- Today it is a Heroic companion: it needs your existing Heroic install and reuses its Legendary + login. Standalone mode is planned, not there yet.
- It does not launch games, by design.
- Linux only. Windows/macOS are not supported.

**Install**

- Source: [GITHUB LINK]
- AppImage: [APPIMAGE LINK]
- AUR: `[AUR LINK — coming soon]`

Stack, for the curious: Tauri 2 + Rust + Svelte. GPL-3.0-or-later.

If you try it, I'd genuinely like to hear what works, what breaks, and what you'd change. Bug reports with logs/diagnostics are especially helpful. Thanks for reading — and yes, I'm the author.

---

## 2. Where to post

Ranked plan — **one subreddit per day at most**, adapted to each community's rules:

1. **r/linux_gaming (first)** — Best fit: Heroic/Legendary and Epic-on-Linux users are already there, and questions like "how do I limit Legendary's speed?" show up regularly. Flair: `Software` / `Project` (check current flair list).
2. **r/linux (a day or two later, if the first post got traction)** — Wider Linux audience; frame it as a small open-source utility, not gaming news. Flair: `Software`.
3. **r/opensource (once the repo is public)** — Frame around the spare-time/GPL angle and ask for feedback on code, not downloads. Flair: `FLOSS` / `Project` if available.

Avoid:

- Posting the same text to several subs on the same day — it reads as spam and mods notice.
- r/Fortnite or similar game subs: Epic-anti-bot rules, off-topic for a Linux tool, and self-promo there tends to get removed fast.

Self-promo norms that apply everywhere:

- Disclose authorship in the post itself ("I'm the author"), not buried in comments.
- Be present in the comments for the first hours; expect questions about Heroic dependence, safety, and Windows support.
- Answer criticisms plainly, log bugs as GitHub issues, and credit Legendary/Heroic — this builds on their work.

Timing: weekday evening in the EU/US overlap (roughly 18:00–21:00 CET) tends to get the most eyes across both sides of the Atlantic. Avoid publishing and vanishing.

## 3. FAQ replies

**Why not just use Heroic's max workers setting?**
Fewer workers is not a bandwidth cap. It changes parallelism, not bytes/sec, and it still can't be changed mid-download with a precise MB/s number. The limiter here is a hard cap shared across all workers, adjustable live.

**Is pause real, or kill + resume?**
Real pause. The download process keeps running; the proxy gate stops the data flow and SIGSTOP/SIGCONT freezes it. Resume continues the same process — no restart, no re-verification from scratch.

**Does it need root, a VPN, or proxy configuration?**
No root, no VPN, and no manual proxy setup. It starts a local CONNECT proxy for Legendary's own traffic only; nothing else on your system is routed through it, and there's no MITM — Legendary still talks to Epic itself.

**Does it work without Heroic?**
Not yet, honestly. Today it detects your existing Heroic install and reuses its bundled Legendary 0.21.1 and your login. Standalone mode (its own Legendary + Epic login) is planned.

**Windows / macOS?**
Not supported. Linux desktop only, by choice — that's where Heroic users who asked for this live.

**Is it safe with my Epic login?**
It never sees your password. It reuses the Legendary config/login already set up by Heroic on your machine, the same session Heroic uses to download and update your games.

**Where's the source / what's the license?**
Source: [GITHUB LINK]. GPL-3.0-or-later. The download engine is Legendary (AGPL) via Heroic's bundle; NoedM is the GUI/queue/limiter/proxy around it.

## 4. Checklist before posting

- [ ] GitHub repo public, README has install instructions + screenshots
- [ ] First release published; replaced `[GITHUB LINK]` and `[APPIMAGE LINK]` with real URLs
- [ ] AUR `-bin` package exists, or leave `[AUR LINK — coming soon]` as is
- [ ] Screenshots attached: `[SCREENSHOT: downloads page]`, `[SCREENSHOT: limiter mid-download]`
- [ ] First comment ready with install instructions and known limitations
- [ ] Read the target subreddit's rules and flair options; one subreddit per day
- [ ] Pin nothing (Reddit posts can't be pinned by regular users anyway) — just stay around to answer comments
