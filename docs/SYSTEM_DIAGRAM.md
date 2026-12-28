# System diagram

This page has two diagrams of LightPhotos. The component diagram shows the modules and
the connections between them. The sequence diagram shows the path of one photo from a
click to the screen.

## Components

The app binary is `src/main.rs` and its folders. It uses the lib, `src/lib.rs`. The lib
does not use egui, winit or wgpu. Each folder under `src/` is one module, in one crate:

| Folder | Crate | Diagram group |
|---|---|---|
| `shell/`, `web/` | app | Platform shell |
| `agent/` | app | Platform shell |
| `app/` | app | App coordinator |
| `ui/`, `renderer/`, `shaders/` | app | Drawing |
| `jobs/` | app | Background work |
| `persist/` | app | Persistence |
| `decode/`, `develop/`, `export/`, `scoring/` | lib | Lib |
| `bin/lightphotos_mcp/` | MCP server | Platform shell |
| `bin/{face,score,seg,sky}_probe.rs`, `decode/rawler/probe/` | probes | not shown |

`navigation.rs`, `autotone.rs` and `i18n.rs` are in the app root. `base64.rs`, `command.rs`,
`control_auth.rs`, `hash.rs`, `paths.rs`, `sidecar.rs` and `worker_pool.rs` are in the lib
root. In the diagram, a path starts at `src/`.

A dashed border shows code that builds on one platform only:

- Blue: macOS.
- Orange: Linux, Windows and the browser.
- Green: the browser.

```mermaid
flowchart LR
    user([User])

    subgraph shell["Platform shell (shell/, web/)"]
        main["main.rs<br/>winit event loop"]
        delegate["shell/macos_delegate.rs<br/>Finder open-document"]
        menu["shell/menu.rs<br/>native menu bar"]
        drive["shell/drive.rs<br/>--drive headless scripts"]
        control["shell/control/tcp.rs<br/>--control loopback JSON"]
        mcp["bin/lightphotos_mcp/<br/>MCP server on stdio"]
        agent["agent/<br/>OpenCode over ACP"]
        profile["shell/profile.rs<br/>--profile (hotpath)"]
        webshell["web/*<br/>web_fs, web_canvas, analytics"]
        webmcp["web/web_mcp.rs<br/>WebMCP tools in the browser"]
    end

    subgraph appg["App coordinator (app/)"]
        app["App (app/mod.rs)<br/>per-frame pump"]
        appmods["nav · keys · loupe · thumbs · adjust · crop<br/>autotone · score · faces · bursts · group_compare<br/>export · presets · histogram · session · web"]
    end

    subgraph uig["Drawing (ui/, renderer/, shaders/)"]
        ui["ui/*<br/>egui chrome: grid, filmstrip,<br/>toolbar, panels, form.rs"]
        renderer["renderer/mod.rs + shaders/shader.wgsl<br/>wgpu loupe image<br/>base.wgsl (base layer), mipgen.wgsl (mips)"]
        rawrender["renderer/raw_render.rs<br/>half-float pipeline (LinearF16)"]
    end

    subgraph bg["Background work (jobs/)"]
        loader["jobs/loader.rs<br/>priority queue, reserved worker<br/>preview/full LRU + thumb LRU"]
        thumbs["jobs/thumbnail.rs<br/>ThumbCache on disk"]
        wpool["worker_pool.rs (lib)<br/>export jobs"]
        spool["jobs/score.rs<br/>ScorePool, 2-4 workers"]
        fpool["scoring/facequality.rs (lib)<br/>FacePool, 1-2 workers"]
        seg["scoring/segmentation.rs (lib)<br/>one thread per request"]
    end

    subgraph lib["Lib (lib.rs)"]
        decode["decode/<br/>image_decode, image_encode,<br/>coregraphics, decode_budget (wasm32)"]
        auth["control_auth.rs<br/>HMAC sign-in"]
        nonmac["decode/image_decode/nonmac_decode.rs<br/>non-RAW decode (image crate), EXIF"]
        rawlerdir["decode/rawler/<br/>every rawler call: RAW decode,<br/>RAW metadata, CR3/RAF preview,<br/>raw_preview (Fast / Quality)"]
        develop["develop/mod.rs<br/>Adjustments → GpuAdjust<br/>Develop (CPU mirror)"]
        imgops["develop/image_ops.rs<br/>crop / tone / rotate, bake_edited"]
        export["export/mod.rs<br/>ExportJob → ExportDest"]
        immich["export/immich.rs<br/>HTTP upload client"]
        judge["scoring/quality.rs + judge.rs<br/>technical score × penalty curves"]
        vision["scoring/vision.rs<br/>VNRequest plumbing"]
    end

    subgraph persist["Persistence (persist/)"]
        folder_store["persist/folder_store.rs<br/>ratings, flags, labels, edits"]
        writeback["persist/folder_store/writeback.rs<br/>off-frame write queue"]
        groups["persist/groups.rs<br/>photo groups / bursts"]
        signal["persist/signalcache.rs<br/>capture time, face quality"]
        prefs["persist/prefs.rs · presets.rs<br/>lr_preset.rs · preset_folders.rs"]
        secret["persist/secret.rs<br/>Immich API key"]
    end

    subgraph ext["Outside the process"]
        folder[("Photo folder<br/>originals, never written")]
        sidecars[(".lightphotos/<br/>*.xmp JSON sidecars<br/>groups/*.json")]
        imageio["Apple ImageIO /<br/>CoreGraphics"]
        applevision["Apple Vision"]
        crates["image · mozjpeg-rs<br/>kamadak-exif"]
        rawlercrate["rawler (LGPL-2.1)"]
        fsa["Browser File System<br/>Access API"]
        gpu["GPU (wgpu)"]
        immichsrv["Immich server"]
        keychain["macOS Keychain"]
    end

    user --> main
    user -. "double-click in Finder" .-> delegate --> main
    menu --> app
    main -- "window_event / key_input" --> app
    drive -- "synthetic events" --> app
    control -- "UserEvent::Control" --> main
    mcp -- "--attach: one request per connection" --> control
    app -- "chat" --> agent
    agent -- "OpenCode starts it" --> mcp
    control --- auth
    mcp --- auth
    webmcp -- "UserEvent::Control" --> main
    mcp -- "--folder: render" --> export
    mcp -- "--folder: run_command" --> sidecars
    profile -- "headless phases" --> loader
    webshell --> app
    webshell --> fsa

    app --- appmods
    app -- "builds frame" --> ui
    ui -- "UiAction, image rect" --> app
    app -- "set_image / set_transform<br/>set_adjustments(GpuAdjust)" --> renderer
    renderer --- rawrender
    renderer --> gpu
    ui --> gpu

    app -- "request_preview / request_full<br/>request_thumb / request_bake" --> loader
    loader -- "poll_all (once per frame)" --> app
    loader --> thumbs
    loader --> decode
    thumbs --> decode
    decode --> imageio
    decode --> nonmac --> crates
    nonmac -- "RAW files" --> rawlerdir --> rawlercrate
    thumbs -- "CR3/RAF preview" --> rawlerdir
    webshell -- "raw_preview" --> rawlerdir

    app -- "ExportJob" --> wpool --> export
    export --> imgops
    export --> decode
    export -- "ExportDest::Immich" --> immich --> immichsrv
    immich -. "api key" .- secret --> keychain

    app -- "ScoreJob" --> spool --> judge
    spool --> imgops
    judge --> vision
    app --> fpool --> vision
    app --> seg --> vision
    vision --> applevision

    develop --> imgops
    app --> develop

    app -- "set / set_adjustments<br/>apply_group_writes" --> folder_store
    folder_store --> writeback --> sidecars
    folder_store --- groups
    app --> signal --> sidecars
    app --> prefs
    decode -. "reads" .-> folder
    sidecars -. "lives in" .- folder

    classDef mac stroke:#1f6feb,stroke-width:2px,stroke-dasharray:5 3
    classDef nonmac stroke:#d97706,stroke-width:2px,stroke-dasharray:5 3
    classDef web stroke:#16a34a,stroke-width:2px,stroke-dasharray:5 3
    class delegate,menu,vision,spool,imageio,applevision,keychain mac
    class nonmac,rawlerdir,crates,rawlercrate nonmac
    class webshell,webmcp,fsa web
```

`shell/control/tcp.rs` runs only with `--control <port>` or while an Assistant chat is open, and not in the browser.
Its threads read the requests. The main thread runs them (`app/control.rs`). In the
browser, `web/web_mcp.rs` registers WebMCP tools that send the same requests.

Every channel signs in and obeys the anchor rule. See
[ARCHITECTURE.md → Automation trust model](ARCHITECTURE.md#automation-trust-model).

`bin/lightphotos_mcp/` is a separate binary. It links only the lib. With `--attach`, it
sends each tool call to `shell/control/tcp.rs`. With `--folder`, no app runs: it writes the
sidecars and renders through `export/`. It takes the folder lock for each write, and refuses
while the app has the folder open (see [the folder lock](design/folder-lock.md)).

`scoring/facequality.rs`, `scoring/segmentation.rs` and the aesthetics part of
`scoring/judge.rs` build on all platforms. On Linux, Windows and the browser, they return
`Err` or a flat base score. Thus, the diagram does not mark them as macOS code.

`jobs/score.rs` builds on all platforms. But `ScorePool::new` returns `None` off macOS, so
scoring runs on macOS only. The diagram marks it as macOS code.

`decode/rawler/` is the only code that calls rawler. It does not build on macOS, so the
macOS app never links rawler (LGPL-2.1).

`renderer/raw_render.rs` builds on all platforms. It draws every `LinearF16` image: rawler's
RAW decodes on Linux, Windows and the browser, and a macOS RAW with the Apple tone curve off.

## Opening a photo

This diagram shows three user actions in sequence:

1. A double-click on a grid cell opens the photo in the Loupe.
2. A scroll or pinch zooms the photo.
3. A number key sets the star rating.

Decode does not occur on the UI thread. A zoom does not cause a decode.

```mermaid
sequenceDiagram
    actor U as User
    participant M as main.rs (winit)
    participant A as App
    participant UI as ui/ (egui)
    participant L as jobs/loader.rs
    participant W as Decode worker
    participant D as image_decode
    participant R as renderer/
    participant C as FolderStore
    participant Q as writeback queue

    U->>M: double-click grid cell
    M->>A: window_event
    A->>UI: run egui frame
    UI-->>A: UiAction::Select(i), open Loupe
    A->>L: request_preview(path, px)
    Note over L: full / preview jobs outrank thumbnails,<br/>one worker is reserved for them
    L->>W: dequeue job
    W->>D: decode at preview size
    D-->>W: DecodedImage
    W-->>L: result on shared channel
    A->>L: poll_all (next frame)
    L-->>A: preview ready
    A->>R: set_image (upload GPU texture)
    A->>R: set_adjustments(GpuAdjust)
    R-->>U: loupe frame
    A->>L: request_full(path) when zoom or a large fit needs it

    U->>M: scroll / pinch to zoom
    M->>A: window_event
    A->>R: set_transform(scale, offset, rot)
    Note over R: uniform update only, no re-decode
    R-->>U: next frame

    U->>M: key "3"
    M->>A: key_input
    A->>C: set(path, 3 stars)
    C->>Q: enqueue WriteOp
    Note over C,Q: background thread writes<br/>.lightphotos/<photo>.xmp<br/>(<photo>.xmp.<pid>-<n>.tmp, then rename)
```
