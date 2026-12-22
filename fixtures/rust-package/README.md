# A program in `.in` that draws with Inuit

`render.in` depends on `inuit-abi`, the C interface of the core of
[Inuit](https://github.com/softwarecorporation/inuit), at the revision that
`inauguration.package` pins. It calls `inuit_render` and draws Rover's companion
screen into a buffer of pixels. No other function of Inuit is called, and `in`
itself links nothing of Inuit.

`scripts/check-rust-package-inuit.sh` builds the program, draws the screen with
the `inuit` program of the same revision, and requires that every pixel is the
same.

## Files

| File | Holds | Where it comes from |
| --- | --- | --- |
| `CompanionScreen.crepus` | The one screen of Rover's phone companions, in the Crepus format | A copy of `apps/companion-shared/CompanionScreen.crepus` in Rover, as it was at commit `72535f2`, copied on 2026-12-22. |
| `context.json` | The values the screen's bindings name, with nothing connected | A copy of `examples/companion/context.json` in Inuit at `8666380`, the revision the package pins. |
| `render.in` | The program | Written for this fixture. |
| `inauguration.package` | The package and its dependency | Written for this fixture. |

Both renderers use `examples/fonts/Geist-Regular.ttf` from the pinned checkout.
The C interface uses one face at weight 400. With a variable font the CLI would
select additional weights for the same screen.
