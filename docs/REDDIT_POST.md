# Reddit announcement draft — NoedM

> **META — read before posting. Nothing in this block goes into the post.**
>
> **Order and timing**
> 1. **r/linux_gaming first**, as a **text post** (not a link post), on a weekday
>    around 17:00–20:00 CET, and stay around for the first hours of comments.
>    That sub is where Heroic/Legendary users who want a download cap actually
>    are. Attach a screenshot (or a short GIF of the limiter moving live) of the
>    Downloads tab.
> 2. **r/linux a few days later** (3–5 days, and only once the first post has
>    landed fine), using the shorter variant below. Same-day crossposting the
>    same text to both reads as spam.
>
> **Rules that constrain this post (checked 2026-12-10)**
> - r/linux_gaming rule 4: no sensationalist titles, no drive-by posts.
>   Rule 7: self-promotion and personal projects are welcome if you engage;
>   low-effort and link-only promotion may be removed. Text post + real
>   engagement, then. Source: https://www.reddit.com/r/linux_gaming/wiki/rules
> - r/linux_gaming rule 5 bans LLM-generated posts outright, and rule 7 says
>   code projects must be upfront about AI use; substantially AI-assisted
>   projects are expected to have 2+ months of dev history behind them. This
>   draft was prepared with AI help, so **rewrite it in your own words before
>   posting** and keep the AI-assistance disclosure line in the body. Note the
>   git history starts 2026-12-07, so expect mods to look at that clause
>   closely; the thing that helps most is being able to talk about the code
>   and the bugs yourself in the comments.
>   Sources: https://www.reddit.com/r/linux_gaming/wiki/rules
> - r/linux: project releases should describe what the software does and then
>   link the project page; own-content posts should stay under 10% of your
>   account activity, and you have to interact with the comments.
>   Sources: https://www.reddit.com/r/linux/wiki/faq/selfpromotion/ and
>   https://www.reddit.com/r/linux/about/rules
> - Flair: check the composer when posting. r/linux usually wants a flair
>   (Software fits); on r/linux_gaming pick whatever software/project flair
>   is offered. Don't guess one that isn't in the list.
>
> **Wording constraints**
> - AUR: say the PKGBUILD recipes are in the repo under `packaging/aur/` and
>   are **not yet submitted to AUR** (registration is temporarily closed).
>   Never claim AUR availability.
> - License: say **GPL-3.0**. That's what the LICENSE file in the repo is and
>   what GitHub reports for the repo.
> - Credit Legendary as a separate project (derrod/legendary, via Heroic's
>   bundle). NoedM is unofficial and not affiliated with Epic or Heroic.

---

## Post for r/linux_gaming

### Title options

1. **Recommended:** I kept throttling nothing and living with 100% bandwidth Epic updates, so I built a small Linux download manager with an actual speed limit
2. NoedM: a download manager for Epic games on Linux, for Heroic users who need a bandwidth cap
3. Heroic's pause kills the download and Legendary has no speed limit, so I built NoedM

### Body (text post, ~300 words)

My connection is shared with the rest of the flat, and Epic updates have a habit of taking all of it. I use Heroic on Linux for Epic games, and launching works fine. Downloads are the painful part: a big update takes the whole connection, there is no knob to say "leave some bandwidth for everything else", and pausing in Heroic kills the download instead of pausing it.

After a few rounds of that I wrote a small separate tool for the download side only. It grew until v0.1.0 felt worth publishing. That is NoedM.

[Attach screenshot: NoedM Downloads tab with the bandwidth limiter card]

NoedM finds the Legendary bundled with your Heroic install (0.21.1 here) and uses it with your existing login. It does not launch games. Heroic stays the launcher; NoedM decides what downloads, when, and how fast.

The limiter is a small local proxy that Legendary's traffic goes through, so the cap is real and shared across all its workers. You can move it mid-download and it applies immediately. Pause stops the flow locally, so resuming continues the same download instead of starting over. The queue survives restarts and can be reordered, and progress/ETA come from the bytes that actually passed through the proxy.

Limitations, honestly: Linux only, Heroic required for now, and v0.1.0 is the first public release, so expect rough edges. Unofficial, not affiliated with Epic or Heroic; Legendary still does all the talking to Epic. Source is GPL-3.0. Disclosure: I wrote much of the code with an AI assistant helping, and I use it on my own machine.

Downloads are on the GitHub release page (AppImage and .deb):
https://github.com/rkestt/noedm/releases/tag/v0.1.0
PKGBUILD recipes are in the repo under packaging/aur/; I have not submitted them to AUR yet because AUR registration is temporarily closed.

Source: https://github.com/rkestt/noedm

If you try it, tell me what breaks. A bug report with the diagnostics export from Settings saves us both a round trip.

---

## Shorter variant for r/linux (post a few days later)

### Title

NoedM 0.1.0: a small Linux download manager for Epic games with a live bandwidth limiter (Heroic companion)

### Body (~150 words)

I released v0.1.0 of NoedM today, a small desktop download manager for Epic games on Linux. It is a companion to Heroic: it detects the Legendary bundled with an existing Heroic install and uses that, while Heroic stays in charge of launching games.

What it adds is control over downloads. There is a global bandwidth cap (slider or a numeric MB/s value) that can be changed mid-download with no restart and no root, a pause that pauses instead of killing the process, a persistent queue with priorities, and progress/ETA from the bytes that actually moved through its local throttle proxy. It also has a library view of owned games, a history tab, tray support and notifications.

Limitations are plain: Linux only, Heroic required for now, first public release. Unofficial, not affiliated with Epic or Heroic. GPL-3.0.

https://github.com/rkestt/noedm/releases/tag/v0.1.0

---

## r/HeroicGamesLauncher

Worth a try after the other two, but expect little: its published rules only cover kindness, no piracy and modmail (https://www.reddit.com/r/HeroicGamesLauncher/about), it is a small support-flavoured community (a couple of thousand members), and a "thing that sits next to Heroic" post fits better where the Heroic-and-Legendary crowd already hangs out, which is r/linux_gaming. If you do post there, a quick modmail first costs nothing.

---

## Post for r/FOSS (third slot, day ~7–10)

> **META — outside the post copy.** Slot it **third**, around day 7–10, after
> r/linux_gaming (day 0) and r/linux (day 3–5), and rewrite it fully for this
> audience. Never same-day copy-paste of the other two.
>
> **Evidence caveat:** direct fetches of reddit.com were blocked during
> recon (403/JS/login walls), so the rule text below comes from
> search-index snippets of https://www.reddit.com/r/foss/ — **re-check the
> rules in-app before posting.**
>
> - Rule 1: promotion must be FOSS — the promoted thing must actually be
>   Free and Open Source Software. The draft leads with the GPL-3.0 source
>   for that reason.
> - Rule 4: no reposting your own project in-sub for at least 30 days.
> - No formal AI-content rule and no %-of-activity rule were found in the
>   snippets, but the sub has a pinned anti-AI-slop debate going and is
>   spam-sensitive, so keep the AI-assistance disclosure in the body anyway.
> - Post as a **text post** with the repo link in the body, never link-only.
> - License wording: the draft says **GPL-3.0** (what the LICENSE file is
>   and what GitHub reports). Note the repo is internally inconsistent —
>   Cargo.toml and the PKGBUILD declare GPL-3.0-or-later — so if a commenter
>   asks, that mismatch is known and unfixed for now.

### Title options

1. **Recommended:** NoedM 0.1.0 — GPL-3.0 Linux download manager for Epic games, built on Heroic's Legendary
2. NoedM 0.1.0 released: queue, real pause and a live bandwidth limiter for Epic downloads on Linux (source on GitHub)
3. I released NoedM, a GPL-3.0 Heroic companion that does Epic downloads with a hard speed cap you can move mid-download

### Body (text post, ~180–220 words)

I put v0.1.0 of NoedM up today. It is a small Linux download manager for Epic games that sits next to Heroic: it finds the Legendary bundled with your Heroic install, reuses that login, and never logs into Epic itself. NoedM is the part around it: a queue that survives restarts, pause that actually pauses, and a global bandwidth limiter you can move while a download is running. No root involved; the limiting happens in a small local proxy on your own machine.

The source is GPL-3.0 and on GitHub if you would rather build it than take the binary: `pnpm install`, then `pnpm tauri build` (Rust 1.85). It is local-first by design, and PRODUCT.md lists "no telemetry by default" as one of the project's principles. Plain limits: Linux x86_64 only today, Heroic required, and this is the first public release. Unofficial, not affiliated with Epic or Heroic. PKGBUILD recipes are in the repo under packaging/aur/ but are not submitted to AUR yet, since AUR registration is temporarily closed.

One disclosure, since it matters in a place like this: I wrote much of the code with an AI assistant helping, and I run the result on my own machine.

Release (AppImage and .deb): https://github.com/rkestt/noedm/releases/tag/v0.1.0
Source: https://github.com/rkestt/noedm
