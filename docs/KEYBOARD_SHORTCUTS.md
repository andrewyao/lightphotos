# Keyboard shortcuts

Press `?` (`Shift`+`/`) in the app for the built-in overlay. This file lists the
same bindings in the same order, plus the ones the overlay leaves out. `Cmd` is
the primary modifier on macOS. On Linux, Windows and the browser it is `Ctrl`.

## Navigate

| Key | Action |
| --- | --- |
| `E` / `G` | Editor (Loupe) / library (Grid); `E` opens the selected photo from the Grid |
| `Enter` or `Space` | Open the selected photo (in the library) |
| `Esc` | Step back one level; from the folder list, prompts to quit (not in the browser) |
| `←` / `→` | Previous / next photo (in the editor); move the selection (in the library grid) |
| `↑` / `↓` | Move the selection (in the library grid); zoom in / out in 10% steps (in the editor) |
| `PageUp` / `PageDown` | Previous / next photo while the detail or develop panel has focus |
| `Cmd`+`O` | Open the folder picker |

## Select

| Key | Action |
| --- | --- |
| `Cmd`+`A` | Select all in the current folder |
| `Shift`+click | Range-select |
| `Cmd`+click | Toggle one cell's selection |
| `Shift`+arrows | Extend the selection (library) |
| `Cmd`+`G` | Group the selected cells into one stack; a selected stack brings all its members |
| `Cmd`+`Shift`+`G` | Ungroup the selected stacks; their photos come back selected |
| `Shift`+`Delete` | Delete Group: for the selected stacks, either Remove Group (keep every photo as a single) or move every member to the Trash (in Apple Photos, to its Recently Deleted) |

## Rate, flag and label

| Key | Action |
| --- | --- |
| `0` `1` `2` `3` `4` `5` | Set star rating 0-5 |
| `Shift`+`0`-`5` | Set the rating and go to the next photo |
| `P` / `X` / `U` | Pick / reject / unflag |
| `` ` `` | Pick, or unflag a picked photo |
| `6` `7` `8` `9` | Red, yellow, green or blue label; press again to clear |

## Zoom and pan (in the editor)

| Key | Action |
| --- | --- |
| `Space` | Cycle zoom: fit, then 2× fit, then 100% |
| `Cmd`+`0` | Fit to window |
| `Cmd`+`1` | 100% (1:1 pixel) |
| `Cmd`+`=` | Zoom in (20% step) |
| `Cmd`+`−` | Zoom out (20% step) |
| `↑` / `↓` | Zoom in / out (10% step) |
| Scroll | Zoom at the cursor |
| `Shift`+scroll | Pan horizontally |
| `Alt`+scroll | Pan vertically |
| `Shift`+`Alt`+scroll | Trackpad zoom |
| `Space`+drag | Pan |

## Edit

| Key | Action |
| --- | --- |
| `Cmd`+`Z` | Undo the last change: a slider drag, a reset, a crop, a preset, Auto Tone, a pasted look, or a rating, flag, label, rotation or stack change. A batch is one step |
| `Cmd`+`Shift`+`Z` | Redo the change the last undo took back. A new change clears what can be redone |
| `Cmd`+`[` / `Cmd`+`]` | Rotate image −90° / +90° |
| `R` | Crop |
| `C` | Compare: 2 to 6 selected photos, grouped or not, or else the photos in the selected stack, with a shared zoom square |
| `Y` | Before / after compare |
| `M` | Linear Gradient mask: drag on the photo from where the effect is full to where it ends. `M` again puts the tool down |
| `Shift`+`M` | Radial Gradient mask: drag out from its center. A click without a drag adds a default-sized one |
| `K` | Brush mask: paint on the photo. With a brush mask picked, strokes add to it; with none, the first stroke makes one. `K` again puts the brush down |
| `Cmd`+`U` | Auto Tone this photo |
| `Cmd`+`Shift`+`U` | Auto Tone the selection (after a confirm) |
| `Cmd`+`Shift`+`C` | Copy develop settings: choose the sections to carry, then `Enter` copies and `Esc` cancels. The choice is remembered |
| `Cmd`+`Shift`+`Y` | Apply settings to the selection (after a confirm) |
| `Cmd`+`Shift`+`N` | Save the photo's settings as a new preset, named in a prompt |
| `Cmd`+`Shift`+`E` | Open or close the export form: a folder (`Exports/` by default) or an Immich server, and an output size. `Enter` exports, `Esc` closes. Edits are baked in and files are never overwritten |
| `Delete` | Move the selection to the Trash, after a confirm; a selected stack counts as all its photos. In Apple Photos, macOS asks instead and the photos go to Recently Deleted. In the browser, deletes permanently |

## Keyboard focus

| Key | Action |
| --- | --- |
| `F6` / `Shift`+`F6` | Cycle focus between regions (folders, grid, toolbar, develop, filmstrip) |
| `Tab` / `Shift`+`Tab` | Next / previous item in the focused region |
| `?` | Show or hide the help overlay |

## Modes with their own keys

Crop and Touch Up take over the keyboard while they are active. Other keys do
nothing, so a stray arrow or digit cannot move the selection out from under the
edit.

| Key | Action |
| --- | --- |
| `R` / `Enter` | Commit the crop |
| `Esc` | Cancel the crop, or leave Touch Up |
| `Delete` / `Backspace` | Delete the selected touch-up |
| `Cmd`+`Z` | Undo the last Touch Up change, a spot or a generative fill |

While cropping, drag the edges to resize and hold `Shift` to keep the ratio.

In Touch Up:

| Key | Action |
| --- | --- |
| `Q` | Touch Up on / off |
| `[` / `]` | Brush size |
| `Shift`+`[` / `Shift`+`]` | Brush feather |
| Scroll | Brush size |
| `Shift`+scroll | Brush feather |
| `O` | Show or hide the spots and the fill pins |
| `Shift`+`O` | Select the next spot |

With `+ Brush` lit under Touch Up (desktop builds, with ComfyUI enabled in
Settings):

| Key | Action |
| --- | --- |
| Drag | Paint the area to fill; letting go sends it |
| Click a pin | Pick that fill |
| `Enter` | Generate again from the area kept after a failed or cancelled generation |
| `Esc` | Stop the running generation; press again to drop the kept area, and again to leave Touch Up |
| `Delete` / `Backspace` | Delete the picked fill |
| `Cmd`+`Z` | Undo the last fill, Generate More or delete |

On the Masks page, a mask tool or a picked mask takes these keys. The others
work as usual.

| Key | Action |
| --- | --- |
| `Esc` | Put the mask tool down, or let go of the picked mask |
| `Delete` / `Backspace` | Delete the picked mask, not the photo |
| `Shift`+scroll | Over a radial mask's center, change its feather |
| `Cmd`+`Z` | Undo the last mask change; a whole handle drag or brush stroke is one step |

With the Brush armed:

| Key | Action |
| --- | --- |
| Drag | Paint a stroke |
| `Alt`+drag | Erase, as the panel's Erase toggle does |
| `[` / `]` | Brush size |
| `Shift`+`[` / `Shift`+`]` | Brush feather |
| Scroll | Brush size |
| `Shift`+scroll | Brush feather |

Lightroom also sets the brush's Flow with the number keys. Here they still
rate the photo.
