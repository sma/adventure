# Gaukler Script API

Game scripts are JavaScript (QuickJS, ES2023) loaded as ES modules: first `engine/prelude.js`, then
`game.js`, then every `.js` file under `scripts/` (recursively, alphabetically). Modules may `import`
helpers from each other with relative paths. Definitions register themselves by id, so load order
does not matter.

Editor support: `engine/gaukler.d.ts` declares all of this API in TypeScript, and the `jsconfig.json` in
the repository root makes editors (VS Code and anything else using the TypeScript language server)
use it for the games' scripts: completion, documentation on hover, and errors for typos (`checkJs`).
Check from the command line with `tsc -p jsconfig.json` (TypeScript ≥ 5). When the prelude changes,
change the declarations with it.

> **The one rule:** keep no game state in JS variables. Everything that must survive a reload or a
> save goes into `vars`, `actor.vars`, `obj.vars`, object states, inventories, … — all of which live
> in Rust. Module-level `let counter = 0` is lost on every hot reload. The engine warns when a script
> creates global variables.

## Registration

| Function | Purpose |
|---|---|
| `game({...})` | title, `startRoom`, `startSpawn`, `party`, `activeActor`, `verbs`, `verbGrid`, `defaultVerbs`, `theme`, `talkSpeed`, `hitTest` (`"rect"`/`"pixel"`), `fallback` |
| `room(id, {...})` | `name`, `background`, `music`, `ambience`, `enter(ctx)`, `ambient(ctx)`, `objects` |
| `actor(id, {...})` | `name`, `costume`, `talkColor`, `walkSpeed`, `portrait`, `startItems`, `startRoom`, `startPos`, `size`, `talkOffset`, `footsteps`, `defaultVerb`, `touchable`, `opacity` (0–1, see-through actors), `fallback`, verb handlers, `receive` |
| `item(id, {...})` | `name`, `icon`, `state`, `states` (`{ id: "icon.png" }` or `{ id: { name, icon } }`), verb handlers, `useWith`, `giveTo` |
| `dialog(id, {...})` | `intro`, `enter`, `outro`, `options` (see Dialogs) |
| `test(id, async t => ...)` | headless walkthrough test (see below) |

### Objects (inside `room(...).objects`)

```js
shiftBell: {
  name: "shift bell",
  state: "silent",
  states: {
    silent:  "objects/guardRoom/bell.png",
    ringing: { anim: "objects/guardRoom/bell_ringing.png", frameSize: [24, 32], fps: 10, loop: false },
  },
  defaultVerb: "push",          // left click without a selected verb
  visible: true, touchable: true,
  exit: { to: "wobblyCorridor", spawn: "fromGuardRoom" },   // makes it an exit
  z: 120,                       // draw order if the room file gives no baseline
  lookAt: "…", push: byActor({...}), useWith: { mace: async (ctx) => {...}, default: "…" },
}
```

Geometry (hotspot polygon, position, walk-to point, facing, baseline) lives in
`rooms/<id>.room.json` and is edited in the room editor.

A click hits what is drawn in front. Hotspots without an image and without a baseline belong to the
background picture: they lie behind everything else, and where they overlap the smaller one wins (a
window in front of its house). A baseline sorts a hotspot among the actors instead.

## Reactions

Wherever a handler is expected, these forms work:

- **String** – the acting hero says it.
- **Array of strings** – one per call, in order; the last one repeats (counter kept in the state).
- **Function** `async (ctx) => …` – `ctx = { actor, verb, obj, target, item, room, proceed }`. If it
  returns a string, the hero says it.
- **`byActor({ elowen, florian, bruni, default })`** – chosen by the acting hero.

`proceed()` runs the engine default (e.g. leave through an exit).

### Resolution order

- One target: `target[verb]` → engine default for exits/`walkTo` → `actor.fallback[verb]` →
  `game.fallback[verb]` → `actor.fallback.default` → `game.fallback.default` → engine default
  (“I can't do that.”, `lookAt`: “It's a …”).
- `Use X with Y`: `Y.useWith[X]` → `X.useWith[Y]` → `Y.useWith.default` → `X.useWith.default` → fallbacks.
- `Give X to Y`: `Y.receive[X]` → `X.giveTo[Y]` → `Y.receive.default` → `X.giveTo.default` → hero-to-hero
  transfer (engine) → fallbacks.

## Access

| Name | Meaning |
|---|---|
| `actors.<id>`, `items.<id>`, `rooms.<id>`, `rooms.<id>.objects.<id>` | handles (state is read live from Rust) |
| `here` | current room, `active` | active hero, `party` | heroes |
| `vars` | global game variables (JSON values); also `actor.vars`, `obj.vars`, `item.vars`, `room.vars` |

### Actors

`await a.say(...lines)`, `await a.walkTo(objId | spawnId | [x, y] | otherActor)`, `a.face(dir | actor | obj)`,
`await a.play(anim, { hold })`, `a.stopAnim()`, `await a.untilEvent(name)`, `a.place(room, spawn | objId | [x, y])`,
`a.leave()`, `a.stop()`, `a.isIn(room)`, `a.give(item)`, `a.take(item)`, `a.has(item)`.
`play` resolves after one pass of the animation (half a second if the costume lacks it); with `hold`
the animation stays afterwards, on its last frame or looping, until `stopAnim()`.
Properties: `id`, `name`, `room`, `pos`, `facing`, `inventory`, `costume` (rw), `follows` (rw), `visible` (rw),
`idle` (rw, standing animation override).

### Objects and items

`obj.state`, `obj.visible`, `obj.touchable`, `obj.name` (all read/write), `obj.vars`.
`item.name`, `item.state` (rw), `item.owner`, `owner(itemId)`.

### Flow

`await wait(ms)`, `start(asyncFn)` (background task), `await all(...promises)`,
`await cutscene(asyncFn, { onSkip })` (locks input; Esc runs it to the end in fast mode),
`await credits(...lines)` (scrolling end credits on black; lines starting with `#` are headings),
`await goTo(room, spawn)`, `rnd(a, b)` (deterministic), `log(...)`.

### Rooms and camera

`here.walkArea(id).enabled` (rw), `room.visited`, `camera.follow(actor | null)`, `await camera.pan(x)`,
`camera.snap()`.

### UI

`await choose(["…", { id, text }])` → index, `await showText(title, text)`, `await message(text)`.

### Audio

`music(id | null, { fade })`, `ambience(id | null, { fade })`, `sound(id, { at, volume, pitch, wait })`,
`stopSound(handle)` with the handle `sound` returns (without `wait`). `at` may be an actor, an object or
`[x, y]` (stereo panning by stage position, quieter further back). `fade` is the crossfade in seconds
(default 1).

Files: `assets/music/<id>.song|ogg|wav`, `assets/ambience/<id>.song|ogg|wav|sfx`,
`assets/sfx/<id>.sfx|wav|ogg` (ids may contain folders, e.g. `steps/stone`).

- A room's `music` starts when the room is entered (crossfade, 1 s); the same track keeps playing.
  Rooms without `music` keep the current track. `ambience` belongs to the room (none = silence).
- Footsteps: costume `step` events (or procedural bobbing) play `sfx/steps/<surface>`, where the
  surface comes from the walk area's `footsteps`, else the room file's `sounds.footsteps`. An actor's
  `footsteps: "none"` silences it, any other value replaces the sound id.
- Volumes and mute (`M`) are stored in `saves/settings.json`, not in save games.

## Dialogs

```js
dialog("gnatz", {
  async intro() { await actors.gnatz.say("Ticket?"); },          // when dialog.run starts
  options: [
    { id: "price", text: "How much?", once: true, async run() { … } },
    { id: "hero", text: byActor({ florian: "Don't you know who I am?", default: "We're heroes!" }) },
    { id: "pay", text: "Here.", when: () => active.has("gulden"), async run({ end }) { …; end(); } },
    { id: "more", text: "About the dungeon…", goto: "gnatzDungeon" },   // sub-dialog
    { id: "bye", text: "Bye.", exit: true },
  ],
});
dialog("gnatzDungeon", { async enter() { … }, options: [ …, { id: "back", text: "Back.", goto: "gnatz" } ] });

talkTo: () => dialog.run("gnatz"),
```

- `text`: string, function `(ctx) => string` or `byActor`. `when`: condition. `once`: gone after it was
  chosen. Chosen options are stored (`dialog.used(id, optionId)`) and shown dimmed afterwards.
- The active hero says the chosen text before `run` (unless `silent: true`).
- `run(ctx)`: `ctx = { actor, dialog, vars, end(), goto(id) }`; `ctx.vars` are the dialog's variables.
- The dialog ends with an `exit` option, `end()`, or when no option is left; then `outro` runs.
- Tests answer with option ids: `await t.choose("price")`; `t.options()` lists the offered ids.

## Saving

Save games contain only the Rust state (`World`): saving is refused during cutscenes, dialogs and
running verb handlers. Loading shows the room again without its `enter` script, restarts its
`ambient` task and restores music and ambience. Player keys: `Esc` menu (8 slots, options, keys),
`F5`/`F9` quick save/load, `Space` pause, `F1` key help. `--load <slot>` loads at startup.

## Tasks

Every handler runs as a task with an owner (hero, room, ambient, cutscene, global). Leaving a room
cancels its `ambient` task; a reload cancels everything and restarts the current room's `ambient`.
Cancelled awaits reject silently. A script that runs longer than 100 ms without awaiting is aborted
and reported.

## Tests

```js
test("walkthrough", async (t) => {
  t.as("elowen");
  await t.do("talkTo", "shopkeeper");     // walks there and runs the real handlers
  await t.choose("sell");                 // option id, text or index
  await t.do("give", "shopkeeper", "gulden");
  await t.goTo("street");                 // through the exit leading there
  t.expect(actors.elowen.has("key"), "bought the key");
  await t.shot("street");                 // saves/shots/test-street.png
  t.sounds();                             // sound ids since the last call
});
```

Run with `gaukler games/<game> --headless --test walkthrough` (exit code 0/1).

## Console (dev mode, `` ` ``)

Every line is evaluated in the game context: `vars.x = 3`, `actors.bruni.walkTo([100, 140])`,
`rooms.guardRoom.objects.shiftBell.state = "ringing"`, `goTo("tavern", "door")`.

## Dev mode (`--dev`)

The dev tools live on the game screen itself, in a 4×6 pixel font: a menu bar at the top switches
the inspector and audio windows (move them by the title bar, fold with `▾`, resize at the lower
right corner), the console, the room editor and the overlays; its "Game" menu goes to rooms,
places actors, gives items, and saves or loads snapshots. Where the tools are, the game does not
see the mouse; while one of their text fields has the focus, it does not see the keyboard.

| Key | Action |
|---|---|
| `F2` | dev tools on/off |
| `` ` `` | console down/up (`Esc` closes it as well) |
| `F3` | room editor on/off (game time stands still; the stage is the canvas, the panel below it holds the tools) |
| `F4` | overlays: hotspots, walk areas, baselines, walk-to points, spawns, scale lines, paths |
| `Alt`+click | select an object/actor in the inspector |
| `Ctrl+R` | reload everything |
| `Ctrl+Z` / `Ctrl+Shift+Z`, `Ctrl+S` | editor undo/redo, save (also automatic 1 s after a change) |

Inspector: one level at a time; click an entry to go in, a name in the path line on top to go back.
Click a value to edit it (JSON, or plain text for strings), bools toggle, right click deletes a map
entry or list element. Snapshots are stored in `saves/snapshots/`. Headless screenshots with a dev
tool open: `--headless --dev --shot out.png --dev-tab inspector|editor|audio|console`.
