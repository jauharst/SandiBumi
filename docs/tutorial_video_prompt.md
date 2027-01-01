# Tutorial video prompt: the SandiBumi guidebook as a video series

Turns the guidebook (`docs/guide/`) into narrated tutorial videos with the Agent Video Toolkit
(https://github.com/digitalsamba/agent-video-toolkit, MIT), cloned at `D:\agent-video-toolkit`.
Checked on 2027-01-01 against toolkit commit `c7a709c` and the guidebook at 19 books and 98 chapters.

Open a session in `D:\XX. SandiBumi`, add `D:\agent-video-toolkit` to it, and paste the block.

```
Make a narrated tutorial video series for SandiBumi that covers every chapter of its guidebook.
Build a pilot first, then stop for my review.

CONTEXT
- The list of what to cover is docs/guide/chapters/*.html: 98 chapters (52 modules, 45 tools,
  1 first-hour walkthrough) in 19 books. The order is the one in docs/guide/book/index.html.
  Recount before you start; if the number has changed, the new count is the target.
- One episode per book (19). One video chapter per guide chapter, in book order.
- Toolkit: D:\agent-video-toolkit. Read its CLAUDE.md, templates/howto/README.md, docs/timing.md,
  docs/voiceover.md, docs/captions.md and docs/qc.md first. Use the howto template: it has
  chapters, scenes timed to the narration, and several episodes in one project.
- Project folder: D:\agent-video-toolkit\projects\sandibumi-guide (git-ignored there). Scripts,
  audio, captures and renders stay in it. Nothing is written into the SandiBumi repo.

WHAT EACH CHAPTER SAYS
The guide chapter is the script source. Shorten it for speech; do not read it aloud. In order:
1. What it is for, and when to reach for it.
2. The idea behind it. Equations are copied from that module's `help` entry in
   docs/generated/module_manifests.json, never from memory.
3. The steps, one scene per step, on the real screen.
4. How to read the result.
5. The main pitfall, and what the application refuses. Where the chapter opens with a refusal
   (the example wells lack an input), show the refusal and its fix. Never fake a result.
Chapter 8.6 (multimin) is retired: one short scene that sends the viewer to SandiMin.
Audience, as the guide was ruled: a newcomer can follow it, and a senior interpreter still hears
what each control changes.

PICTURES
- Capture the running application again for every scene. The PNGs in docs/guide/img date from
  August 2026 and show an older interface (old heading font, emoji buttons, source notes on the
  panes). Use them only as a shot list.
- Before scripting a step, do it in the current application. Where the chapter's wording no
  longer matches the screen, follow the screen and list the chapter in GUIDE-DRIFT.md.
- Capture from a sandboxed copy, the way the guide was made: its own SANDIBUMI_CONFIG_DIR,
  WEBVIEW2_USER_DATA_FOLDER and working folder, driven through the WebView2 debug port. Ask the
  app which project is open and stop if it is not inside the sandbox. Close it by closing the
  window, never by killing it. Leave port 1420 free afterwards.
- The toolkit's /record-demo opens a web page in a browser. SandiBumi has no backend there, so
  do not use it.
- Data: the SANDI-* wells in `dataset for test/examples` only. Default theme, Sources off, and
  only the pane being taught beside the log or plot it drives.
- Show captures with the template's `watch` scene. Zoom so the control being named is readable
  at 1080p. Do not redraw the interface, and do not use generated pictures of it.

LOOK
- Make brands/sandibumi in the toolkit from docs/design_organic/organic-tokens.css: Figtree,
  cream ground, terracotta #c67139. The mark comes from public/logo-mark.svg. That file is traced
  and has a cream tile, so check that the template's mark reader draws it properly.
- Point src/brand.ts at it and run scripts/ident.py, so that none of the toolkit's own name,
  logo, colours or intro clips appear.
- No terminal scenes and no typed-prompt questions. This is a desktop application.

RULES
- No petrophysical value is invented. Every number said or shown comes from the chapter or the
  capture, is listed in facts.json with its source, and is called an example for these wells,
  never a recommended value.
- Cite published literature only, as recorded in the manifest's `help`. Never cite or hint at my
  own studies. My methods are "SandiBumi's own method". No client, field or vendor file names.
- Plain spoken English. Say "gamma ray" and show GR. Technical terms stay in English. Run
  tools/copy_lint.py and the ai-tell-taxonomy and natural-narration skills on every script.
- I enter all keys and create all accounts myself. Never ask for a key in chat.
- Only narration text may go to an online voice service. Captures, project files and voice
  recordings are not uploaded: without private storage set up, the toolkit falls back to public
  file hosts.
- Publish nothing. No /publish and no upload. Skip the vertical Shorts unless I ask.

STAGE 0: READY
Check that Node 22 or later, uv, ffmpeg and ffprobe run, and that templates/howto renders as
shipped. Ask me before installing anything that is missing. Then ask me these together:
  a. Voice: ElevenLabs, or Qwen3 on my own Modal account. The toolkit's offline voice needs an
     Apple computer, so it is not an option on this machine.
  b. Narration language: English like the guide, or Bahasa Indonesia with English terms.
  c. Who will watch, and where it will be shown. Remotion, which renders the video, needs a paid
     licence for some companies: read its current licence terms and tell me where I stand.

STAGE 1: PILOT, THEN STOP
Episode 05, VSH (2 chapters: vsh_gr, vsh_dn).
1. Write COVERAGE.md: every chapter id with its episode, and the states script, captured, voiced,
   rendered, reviewed. This file is how you resume in a later session.
2. Write the script and shot list, and show me before paying for any voice.
3. Capture, voice, caption, lay out, check stills of every scene, then render.
4. Show me the video, its contact sheet, the running time, the measured voice cost, and your
   estimate for the other 18 episodes worked out from those measurements.
Also test the chapter track at 13 stops, because book 02 has 13 chapters. If it cannot be read,
propose how to split that book.
STOP. Do not start another episode until I say "go ahead".

STAGE 2: THE OTHER 18 EPISODES
Book 01 first, then in book order, one episode at a time. Update COVERAGE.md after each step.
Report each finished episode in a few lines. Stop if a chapter cannot be captured, and say why.

DELIVER
Per episode: a 1920x1080 MP4 at the toolkit's loudness target, an SRT subtitle file, a chapter
list with times, and facts.json. For the series: COVERAGE.md and GUIDE-DRIFT.md.

DONE WHEN
- A script compares the chapter files with COVERAGE.md and the rendered chapter lists, and every
  chapter appears exactly once. Show its output.
- tools/qc.py --render passes on every episode, and each file was written by that run.
- Every number in the narration is in facts.json.
- A search of all scripts, subtitles and captions finds no client name, no study of mine and no
  toolkit branding, and you have looked at one frame of every scene for the same things.
- I have watched and accepted each episode. Your own check does not replace that.
```
