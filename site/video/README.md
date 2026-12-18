# Agent Relay videos

The product tour runs for 67.31 seconds at 1920 × 1080. The [README loop](github-demo/) runs for 12 seconds at 1280 × 720, with no audio. Both projects use Hyperframes 0.10.46 at 30 fps. They use the native Web Animations adapter (`data-no-timeline`), with absolute times in seconds and no external scripts. Keep the two directories together when rendering the tour. The loop also works on its own.

## Render the product tour

Start in this folder with Node, Chrome, FFmpeg and FFprobe available. In Colab, copy the five original narration files into the ignored `audio/` folder before checking or rendering. The source paths are relative to this folder.

| File | Start (s) | Source length (s) |
| --- | ---: | ---: |
| `audio/01_hook.wav` | 0.400 | 10.063 |
| `audio/02_circles.wav` | 11.013 | 12.362 |
| `audio/03_gateway.wav` | 23.925 | 10.655 |
| `audio/04_hosted.wav` | 35.130 | 9.297 |
| `audio/05_apps_and_cta.wav` | 44.976 | 20.784 |

The original gateway take names a different database. Two audio regions in [index.html](index.html) skip source seconds 4.065–4.952 and keep a short pause after “gateway”. If you record a new take, replace both regions together. The other four takes play in full.

```sh
npx --yes hyperframes@0.10.46 check --strict
npx --yes hyperframes@0.10.46 snapshot --at 3.9,8,21,27,33,36,43,54,60,65
npx --yes hyperframes@0.10.46 render --fps 30 --gpu --output renders/agent-relay-demo.mp4
```

Omit `--gpu` when the runtime lacks a hardware encoder. Browser capture auto-detects GPU support separately. Set `HYPERFRAMES_BROWSER_PATH` to the installed Chrome executable if browser discovery fails.

## Render the silent loop

```sh
cd github-demo
npx --yes hyperframes@0.10.46 check --strict
npx --yes hyperframes@0.10.46 render --fps 30 --output renders/desktop-demo.mp4
ffmpeg -i renders/desktop-demo.mp4 -vf 'fps=10,scale=832:468:flags=lanczos,split[s0][s1];[s0]palettegen=max_colors=96[p];[s1][p]paletteuse=dither=none:diff_mode=rectangle' -loop 0 renders/desktop-demo.gif
```

The wide desktop image is a capture of the app UI with sample data. The animated pairing and traffic diagrams illustrate the controls with example names and limits. The app’s two SVG paths form the ring. The local Latin variable fonts are Inter and JetBrains Mono from Fontsource, each with its OFL license under [assets](github-demo/assets/).
