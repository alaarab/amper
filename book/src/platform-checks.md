# Check a game at different screen sizes

1. Open a dense map at 2560 × 1440. Zoom out and repeat at 3840 × 2160.
   Check the first and last rows for gaps. Read `Stats::draws` after drawing.
   The canvas splits large frames into ordered batches on WebGPU and WebGL2.
   The vertex buffer uses at most 4 MiB. Each frame still uploads 80 bytes
   per quad plus one uniform block.
2. Give a narrow `text_input` a value such as `Latin عرب Latin`.
   Double the UI scale. Select the value and move the caret to both ends.
   Inputs scroll horizontally. Leave `wrap` off. Use a `text` widget for
   wrapped instructions. Line breaks in input values display as spaces.
3. Put cooked files in `site/assets/` and the launcher in `site/index.html`.
   Run `amper export web --from site`. Compare the files under
   `build/web/assets/` with the cooked files. Project assets stay out.
