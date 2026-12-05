# Layout Lens

Live Pikmin 2 layouts for a runner's stream: the `p2live` seed detector on the OBS Virtual Camera,
with a setup wizard, saved profiles and the layout drawn by CaveGen3.
Milestone 3 of `docs/realtime-obs.md`.

```bash
cargo build --release --manifest-path p2live/app/Cargo.toml
p2live/app/target/release/layout-lens.exe            # the window
```

**As a standalone app:** `layout-lens.exe` is one file. CaveGen3's data for the game is built
into it and unpacked into the temp folder on first run, and the letter and digit images the
detector matches (`p2live/data/letters`, `p2live/data/digits`) are built in too, so it can be
copied anywhere and double-clicked. (`P2LIVE_LETTERS` / `P2LIVE_DIGITS` can point at other
image folders for testing.) Settings are saved next to it (`layout-lens-settings.json`), or in the user's
settings folder when that place is not writable. Video files need ffmpeg on PATH, and links
need yt-dlp.

**Downloads** for Windows, macOS and Linux are on the repo's Releases page, built by
`.github/workflows/layout-lens.yml` on each `layout-lens-v*` tag.

**Interface language:** English or Japanese, picked at the top of setup's first step and kept
per profile. It is separate from the game's language.

## Using it

1. **In OBS**, click Start Virtual Camera.
   - With Settings › Output type: Source › the game capture, it sends just the game.
   - Otherwise it sends the whole scene, and step 2 finds the game in it.
2. **Run `layout-lens.exe`.** The first time, a four-step setup opens:
   1. **Input.** The OBS Virtual Camera is listed first. A capture card works too, when OBS is
      not using it. Or a recorded run: Browse for a video file, drop it on the window, or paste
      a YouTube link (see **Recorded runs**).
   2. **Game picture.** It is found from what moves on screen while you play. Drag the corners to
      adjust.
   3. **Category** (Pay Off Debt, All Treasures or a Challenge Mode category), **console**
      (GameCube/Wii/Wii U or Switch) **and game language** (or detect automatically).
   4. **Check.** Enter any cave; its seed and layout show.
3. **Under the input's picture** (right pane): the input's state and what the detector is doing
   (watching for a cave name, reading it; in Challenge Mode the results screen, the roll being
   read, the levels being judged, the wait for the level select).

The settings are saved next to the exe (`p2live-settings.json`, or `%APPDATA%\p2live` when that
folder is not writable). Later starts go straight to the main view.

- **Profiles** keep the input, the crop, the category and the learned name scale. Once a name has
  been read, later screens read about ten times faster.
- **Setup…** changes the current profile.
- **New run** clears the run, so the next seed is not chained to the last one.
- **✔ This layout is correct** confirms a seed (the anchor): the next sublevels are searched
  just after it first, which is faster and needs fewer letters, and it moves along with each sure
  seed. Seeds are not typed in.
- **Layout luck** (story): each layout is placed among CaveGen's 1000 random layouts of its
  sublevel by the category's judge (pod or at; `data/story_rank_file.txt`, from CaveGen's
  rank file). The header says "better than N% of layouts" and the seconds it saves (−) or loses
  (+) against the median one; the run list has the seconds per sublevel and their sum.
- **◀ ▶ next to a seed** show the layout one RNG state earlier or later, for when the game took
  an extra draw. The count shows beside the seed; "reset" goes back. Marking the seed right
  (the anchor) uses the one shown.
- **The layout picture** shows the pod's facing as an arrow and is turned by quarter turns so the
  pod faces as close to up as it can. The layout's coordinates are turned before it is drawn, so
  every icon stays upright.

## Recorded runs

A video file or a YouTube link is an input like a camera, for reading the seeds of a past run
and for testing. **Open video…** in the top bar starts a setup with a file.

- **A bar under the top row** shows where the video is, with pause, a slider and buttons to jump back
  and ahead (start, ±30 s, ±5 min).
- **Speed:** 1×, 2×, 4×, 8×, or "as fast as possible". Off 1×, every screen is read before the
  video moves on, so nothing is skipped however slow the PC is.
  - JackDraz's Pay Off Debt run: 57 minutes of video in 4 minutes, all 28 sublevels high
    confidence.
  - cmal04 (Challenge Mode, 56 minutes): 93 s; 29 of its 30 roll ends read, all equal to the
    offline reader's. The 30th is the run's last screen, cut off by the video's end.
- **Links** are downloaded first with yt-dlp (at most 480 lines), into the temp folder's
  `p2live-videos`, and reused next time. Streaming is throttled to about twice real time.
- **Finishing setup on a video** starts it again from the beginning, since the setup itself
  takes a while of the video.
- **Copy seeds** (story) and **Rolls read** (Challenge Mode) give the run's results as text.

Jumping in the video starts the detector afresh (the sublevels found stay listed).

## Challenge Mode (attk, key, cmat, 700k)

Pick a Challenge Mode category in setup; step 4 then waits for a results screen instead of a cave.
These modes are CaveGen's real-time manip (`Manip.java`, `Seed.java`), ported:

1. **The score roll.** On each results screen the score digits roll from the global RNG
   (`randInt(9) + 1` per unlocked digit per frame). `p2live::challenge` reads the roll to its end.
   - It is a port of `p2seeds/challenge_results.py` from the challenge-mode-seeds branch.
   - The panel is registered by template, so GC 4:3, Wii and Wii U 16:9 and any crop work.
   - Decoding starts as soon as the digits stop changing, and takes about 1.2 s once the panel's
     position is known. The position is found at the start of the first screen.
   - **Capture size:** results screens are scaled down to 360 lines before they are read. The
     panel matcher was made on 360-line video and does not match a 720p or 1080p picture
     as it is. A 720p copy of the cmal04 clip reads the same at 30 and 60 fps.
   - **Seed −1 / +1** next to "Seed after results" plans again from one random number earlier
     or later, for when the layouts you get do not match the plan.
   - **Without holding A:** the game only slows the screen down (`challengeResult2D.cpp`: A sets
     the speed-up rate). The digits still roll every frame, so the reader has more frames, not
     fewer. If a read comes before the roll starts and fails, it is tried again when the
     digits next stop, and at the screen's end. Not checked on a video: every CMAL runner
     mashes. A screen left up over 30 s is cut at 900 frames.
   - **Other blue screens** are told from the results screen by matching its panel (real ones
     score about 0.9, others under 0.3).
2. **The plan.** Floor 1 of every level is generated and judged with CaveGen3 for the next seeds
   the level select can give. The first one is the roll's last draw + 1004: four menu draws, then
   1000 for the Pikmin dive. This checks out on cmal04, where Cryptic Cavern 1 = `0F129F12`.
   - Ranks come from CaveGen's rank file.
   - **attk** (score attack): levels marked P are preferred, and levels marked I are left out.
     Only layouts in the best `rank threshold` % are shown; **Best % per level** under the grid
     sets it level by level.
   - **key, cmat, 700k** (all levels): the wait and the scrolling are counted, along with the
     layout against the level's average and the volatility of the floors after it. A times
     table adds the expected cost of the levels still to play (see **Times tables** below).
     - 700k is scored with the attk judge, since CaveGen's own 700k judge was never finished.
     - **A floor with no key** (CH18 Hazard Training, 0.4% of its floor 1s) counts as the
       level's average + 120 s: the runner resets and plays the level again. CaveGen counted it
       as a flat 300 s (key) or 500 (cmat). The option shows "no key".
   - **Special targets** (CaveGen's `@CH18,151AC72B,...` lines, in Manip settings): the
     nearest listed seed ahead, within "draws ahead at most", shows above the options with how
     many title loops away it is (4505 draws each), and its countdown when a menu wait reaches it.
3. **When to press A.** The best option shows large: the level, the menu moves from the cursor
   (U/D/L/R) and a countdown to its window, with its seed and rank on a line below and its
   layout filling the rest of the view.
   - It stays picked when its window passes, and stays shown (as played, waiting for the next
     roll) through the next results screen until the next plan replaces it.
   - **key, cmat, 700k:** one level is shown, the one to play. Before the run's first level (no
     level played and no level enter yet) a table of the best 5 shows, with **Playing:** to say
     which of them you go to.
   - **Score attack:** **Playing:** lists every level at its best seed; choose the one you go to
     and its timing and layout show instead. **Options listed** (Manip settings, default 1) adds
     a table of the next best options above the layout; click a row to pick it.
   - The choice is kept when the plan is made again (a setting, a level marked played, seed ±1).
   - **Layouts drawn** (default 1) draws that many layouts side by side: the picked one, then
     the next best.
   - Every setting in Manip settings has a tooltip saying what it does.
   - Frame 0 is the "Don't Save" press. It is placed `seconds of delay` (CaveGen's 2.0 s) before
     the last black frame of the fade to the level select.
   - That fade is found in the captured frames, so the countdown is synced to the video, not to
     the PC clock as CaveGen's was.
   - Getting the seed before the target means the delay is too high; after it, too low.
4. **Played levels and level enters.** The runner is taken to play the level the plan shows (the
   best one, or the one chosen under **Playing:**): at the next results screen it is marked
   played and the menu cursor moves to it. Nothing on screen is needed for that. Click the level
   grid to fix it: a level the runner played without a plan (the run's first) is marked by a
   click. The floor's title card (the level's name in orange on black, CaveGen's "red" test, plus
   a dark-picture check) for 10 game frames is a level enter: it starts the run's clock and stops
   title-loop detection.
5. **Title loops.** Left on the level select, the game goes through the title demo and comes back
   4505 draws later. As in CaveGen, with no level enter, an even number of fades (2 or more) since
   the results screen is a loop. The plan is made again from the menu's state when it faded out
   + 4505, timed from the next fade. (CaveGen's own tracker of the menu's state left out the 61
   frames before the first advance; this one keeps them, like the countdown does.) **Title loop +1** does the same by hand. It can be turned off in Manip
   settings.
6. **Splits.** The run's clock starts at its first level enter. "vs splits" is the time so far
   against the summed splits (CaveGen's `splits`, m.ss per level, in Manip settings) of the
   levels played.
7. **Anchor and seeds by hand.** The last roll's end is the anchor for the next screen. A roll
   the lattice can't solve is then looked up in the next 5 million draws: at least 10 rolling
   digits on one frame and 6 following frames must agree, and no other place may come close.
   The screen then says "found near the anchor", with a warning when its end is unsure. Type a state and click **Anchor** to set
   one yourself, or **Plan from it** to plan as if a roll had ended there (CaveGen's last known
   seed, for when a roll can't be read).

### Times tables

CaveGen's table `t[S]` is, for every set S of levels still to play, the expected time the rest of
the run spends against the levels' averages. It assumes each round offers one random layout per
remaining level and the runner always takes the best "this layout + the rest". It has 2^30 entries
(4 GiB) and takes about 2 days to build.

`t[S]` is very nearly a sum of one number per level and set size: `t[S] ~ sum of w_j(|S|)` over
the levels j in S. That is 900 numbers. The app builds them directly, in `times.rs`:

1. Judge 200,000 random floor 1s per level with CaveGen3. CaveGen used 1,000 quantiles of its rank
   file.
2. For each set size, sample 3,000 sets of levels. Evaluate CaveGen's formula on 4,000 random
   draws, independent per level, using the previous size's numbers. Fit the numbers by least
   squares.

Building all three tables (key, cmat, attk for 700k) takes about 12 minutes on this laptop. The tables are
shipped in `data/times_*.json` (21 KB each), so nothing has to be found or downloaded.

**How close it is.** Simulated over 1,000 full 30-level runs, with the same layout draws for
every method, the time saved per run against average layouts:

| method | size | saved per run |
|---|---|---|
| CaveGen's table | 4 GiB | 261.0 s |
| the shipped table | 21 KB | 260.1 s |
| no table (greedy) | 0 | 223.5 s |

CaveGen's table also had a flaw this build avoids. It paired every level's samples in one fixed
shuffle, so the levels' draws were not independent.

The tables for the three kinds of run:

| category | judge | what a lower score means |
|---|---|---|
| key | key | less time to the key and the exit |
| cmat | cmat | less work to collect every treasure on the floor |
| 700k | attk (score attack) | more points: the judge is minus the pokos and Pikmin, plus time |

Only these built-in tables are used; CaveGen's 4 GiB files are no longer read.

```bash
layout-lens.exe --build-times p2live/app/data --samples 200000   # the shipped tables
```

**What it does not do:**
- **Levels:** the played level is the one the plan showed, not read from the screen, and there
  is no plan before a run's first level unless a level was played before it (no roll precedes it).
- **Timing:** the frame tables are CaveGen's, for GameCube at 30 fps. Its per-level "frames from A
  to the level" are its own rough estimates.
- **Title loops:** detected by CaveGen's fade count, which has not been checked on a video with
  a real title loop. If a floor card is missed (a washed-out capture), the fade into the level
  counts as a loop: the plan is remade and the wrong level can be marked played. Turn "Detect
  title-screen loops" off if that happens, and use **Title loop +1**.
- **An unread roll:** when a results screen cannot be read there is no plan for the level after
  it, so that level is not marked played; click it in the grid.

```bash
p2live challenge video.mp4 --out rolls.json                     # every results screen's roll
layout-lens.exe --headless clip.mp4 --find 7 --run 25 --category key   # the plan, without the window
layout-lens.exe --headless run.mp4 --find 15 --speed 0 --until-end --category key   # a whole run, flat out
# also: --start S, --crop x0,y0,x1,y1, --speed 200, and a YouTube link in place of the file
```

**Checked on CMAL videos:**
- **Roll ends:** the same as the Python reader on all 183 screens of six runs: cmal02 (Wii U,
  Japan), cmal04 (Wii U, USA), cmal08 (GC, Japan), cmal09 (Wii, Japan), cmal13 and cmal26 (GC,
  USA). On cmal09, 16 of the 30 screens are unreadable for both readers.
- **Timing, cmal04 at 3:00 (headless, real speed):**
  - The roll end is `0x2DECAB0E`.
  - Frame 0 falls at frame 387 of the clip.
  - The runner's real A press (frame about 466, 2.6 s after frame 0) lies inside the plan's window
    for the seed they got (`0F129F12`: 0–6.2 s).

## Switch (Pikmin 2 HD)

Pick **Switch** as the console in setup. Pikmin 2 HD's `rand()` is musl's 64-bit LCG
(`docs/switch-rng.md` on the switch-rng branch), so seeds are 16 hex digits.

- **Story:** letter searches, chaining and anchors use the 64-bit generator. Layouts are drawn
  and judged by CaveGen3's Switch mode.
  - tcbtrio's Switch Pay Off Debt run, 53 minutes through the live detector: 30 of 32 sublevels
    come out trusted (high confidence or chained) and all 30 are right, a median 0.8 s after
    the name settles. Names of 12 letters (Hole of Beasts) usually need the chain.
  - Checked on saved letter fits: tcbtrio's EC-1 → EC-2 gives the expected seed and its
    16,424-draw gap.
- **Challenge Mode:** each score digit is `9 * (s >> 49) / 32768 + 1`, and a roll is solved from
  24 digits on a 64-bit lattice.
  - On cmal01 (tcbtrio, Switch): all 30 rolls decode, and consecutive screens are 18,207–117,485
    draws apart, as the Switch study found. Decoding takes 2–6 s a screen, against about 1 s on
    GameCube.
  - Switch's level select is as blue as the results screen. A blue run counts only if it shows
    the results panel: checked off the capture thread on up to three frames half a second
    apart.
- **Menu timing:** the same frame tables, with the durations read from `rand() / RAND_MAX` at 31
  bits. That the game's frame counts and draws (+4, +1000, +4505) are unchanged on Switch is an
  assumption. No Switch run has been timed against the plan yet.

```bash
layout-lens.exe --headless clip.mp4 --find 7 --run 85 --category key --console switch
```

**Checked on cmal01 (headless, two results screens):** both rolls decode, the fade to the level
select gives frame 0, the floor card ("Snack Pit / Sublevel 1") gives the level enter, the blue
level select is skipped, and the plan lists 64-bit seeds.

## macOS and Linux

GitHub builds Layout Lens for both (`.github/workflows/layout-lens.yml`): an Apple silicon and an
Intel `Layout Lens.app`, and a Linux x86-64 binary. **Nobody has run these builds yet.** They
compile and their unit tests pass on GitHub's machines; the window and the camera input have
not been tried on either system.

Two inputs are offered there:

- **Recorded runs** (video files and YouTube links): the same code as on Windows. Needs ffmpeg
  on PATH, and yt-dlp for links.
- **The OBS Virtual Camera,** read as an ordinary camera through the `nokhwa` library
  (`camera.rs`; Windows keeps DirectShow).
  - **macOS:** OBS 30 or later on macOS 13 or later. The first time, macOS asks whether Layout
    Lens may use the camera.
  - **Linux:** OBS's Virtual Camera needs the `v4l2loopback` kernel module
    (`sudo apt install v4l2loopback-dkms` on Debian and Ubuntu).

**Opening the Mac app:** it is not signed by an Apple developer account, so macOS refuses a
plain double-click. Right-click the app, choose Open, then Open again. If macOS says the app is
damaged, run `xattr -dr com.apple.quarantine "Layout Lens.app"` in Terminal.

**Linux:** the window needs OpenGL and X11 or Wayland. The file picker uses the desktop portal;
without one, paste the path or drop the file on the window.

## Parts

| file | what |
|---|---|
| `dshow.rs` | cameras through DirectShow (camera → Sample Grabber as RGB24 → Null Renderer) |
| `capture.rs` | frame sources (camera or video file) and the crop |
| `feed.rs` | finding the game picture (p2seeds' `feed.py`, plus growing out to the darkened edges) |
| `engine.rs` | source → live detector → CaveGen3 drawing, on threads of their own |
| `server.rs`, `overlay.html` | the Browser Source |
| `gui.rs` | the wizard and the main view (egui), and the Challenge Mode view |
| `chengine.rs` | Challenge Mode in the engine: results screens, decoding, the fade, the plan |
| `manip.rs` | CaveGen's manip: menu timing, ranks, option costs, special targets, splits |
| `times.rs`, `data/times_*.json` | the times tables (built from CaveGen3 layouts, 900 numbers each) |
| `rng.rs` | the game's `rand()` per console (GameCube/Wii/Wii U, or Switch) |
| `settings.rs` | profiles |

**Why DirectShow:** the OBS Virtual Camera is a DirectShow filter. Apps that read cameras through
Media Foundation, such as the Windows Camera app (and so Rust's usual camera crates), often don't
list it. OBS, Zoom, Discord and OpenCV use DirectShow, and they do.

**Renderer:** the GUI uses OpenGL (glow). eframe's default wgpu renderer crashed at start on the
dev laptop.

**CaveGen3** comes from GitHub at a pinned revision. Its game data is found in this order:

1. `CAVEGEN3_DATA`;
2. a `cavegen3-data` folder next to the exe (for packaging);
3. the checkout cargo downloaded.

## Testing without the window

```bash
# the engine and the Browser Source on a video (or a camera name): find the game picture for
# --find seconds, then detect for --run seconds
layout-lens.exe --headless clip.mp4 --find 30 --run 150 --category pod
layout-lens.exe --feed video.mp4 30 600     # the game picture found from 30 s starting at 10:00
layout-lens.exe --cameras                   # what DirectShow lists
layout-lens.exe --probe-card clip.mp4 500 760   # Challenge Mode screen tests per frame (blue, black, floor card)
layout-lens.exe --grab "OBS Virtual Camera" 3 frame.png
layout-lens.exe --layout SCx-3 0x5FF0883E scx3.png
```

### Results (2026-11-24)

**Headless run on a 200 s wr17 clip, played at real speed.** The clip's stream layout puts splits
beside the game.
- **Game picture:** found from 60 s of play.
- **HoB 2, 3 and 4:** all equal to the offline seeds, high confidence.
  - Ready 0.98, 0.69 and 0.56 s after the screen settled.
  - Drawn 0.41, 0.06 and 0.08 s after that.
- **The Browser Source** showed each layout with its caption.

**Game picture on nine runs' stream layouts** (`--feed`, 30 s of play):
- Within 2 px of the crop the offline pipeline uses on seven of them.
- On 13_JKira and 05_chemical the top edge came out 14 and 24 px low. The top of the picture
  stayed dark during those 30 s; more play, or a drag in the wizard, fixes it.

**Not tested yet:**
- frames from a real camera or from a running OBS Virtual Camera (it connects at 1280×720 30 fps
  but sends nothing until OBS runs);
- the window itself, by a person.
