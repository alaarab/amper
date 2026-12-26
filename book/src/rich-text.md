# Shape and translate text

1. Load each font with `ui.load_font_as`. Load the regular face first.
   Include bold and italic faces from the same family. If the italic face is
   variable and covers weight 700, `[b][i]text[/i][/b]` uses it at that weight.
   Add fonts that cover the languages you ship. Load a colour emoji font for emoji.
   See [UI](ui.md) for ordered `font_fallbacks`, OpenType features,
   shadows and outlines on screen styles.
2. Store a paragraph alongside your UI state. Register the image named
   `coin` with the UI before drawing it.

   ```rust,ignore
   let mut message = amper_ui::RichText::new(
       "[b]Reward[/b] [img=coin] [url=shop][wave]Visit shop[/wave][/url]",
       "body", 22,
   );
   ```

3. Queue it before composition each frame. Use physical pixels. The
   rectangle wraps and clips the text. Pass elapsed seconds to animate it.

   ```rust,ignore
   let size = ui.rich_text(&mut message, rect, seconds);
   if clicked && message.link_at(pointer - rect.min, seconds) == Some("shop") {
       open_shop();
   }
   ```

4. Try `[i]italic[/i]`, `[color=#ffa040]orange[/color]`,
   `[size=32]large[/size]` and `[shake]alarm[/shake]`. Nest tags and
   close the inner tag first. Escape user input with `input.replace('[', "[[")`.
   Links return metadata. Handle only actions your game recognizes.
   Center a paragraph with `message.set_align(amper_ui::TextAlign::Center)`.
   `End` is the right edge, or the left edge for Arabic and Hebrew. Widen the lines with
   `message.set_line_spacing(1.3)`. An image is as large as the text around
   it, so `[size=32][img=coin][/size]` draws a larger icon.
5. For scalable screen and world labels call
   `ui.set_text_quality(amper_render::Preset::High)`. High uses 48 texels
   per em and Medium uses 32. The first draw converts outlines on the CPU.
   Repeated sizes share the atlas entry. Mobile is the default for text.
   Mobile and WebGL2 use raster glyphs. Colour fonts keep their raster colours.
6. Put a file named `strings.json` next to the editor project manifest.
   Add one row per message. Include the locale tags you want to edit.

   ```json
   {
     "menu.play": {
       "en": "Play",
       "fr": "Jouer"
     }
   }
   ```

7. Open the project. Click the language heading to cycle locales.
   Scroll to a row and click it. Backspace removes the last character.
   Enter saves the row. Escape cancels. The preview expands vowels so
   you can spot long labels. Click Translations to collapse the panel.
8. Load the same JSON with `serde_json::from_slice::<amper_ui::StringTable>`.
   Call `table.get("menu.play", "fr-CA", "en")`. This tries Canadian French,
   French and English in order. A missing translation shows its ID.
   Use `amper_ui::pseudo_localize` before replacing named fields like
   `{player}`. Call `message.set_markup` when the language changes.

## Count things

1. Add a row for each form a language needs. The suffix is a plural category of Unicode CLDR:
   `zero`, `one`, `two`, `few`, `many` or `other`. Always add `other`.

   ```json
   {
     "coins.one": {"en": "{n} coin", "pl": "{n} moneta"},
     "coins.few": {"pl": "{n} monety"},
     "coins.many": {"pl": "{n} monet"},
     "coins.other": {"en": "{n} coins", "pl": "{n} monety"}
   }
   ```

2. Call `table.get_plural("coins", 3, "pl", "en").replace("{n}", "3")`. This gives `3 monety`.
   A missing form uses `coins.other` of the same language. Next comes the default locale with its
   own rule, and last the row `coins`.
3. The rules follow Unicode CLDR 48 for whole numbers. They cover the European languages, Arabic, Hebrew, Hindi and its
   neighbours, Filipino, and languages without plural forms such as Chinese, Japanese, Korean,
   Thai, Vietnamese and Indonesian. Any other language uses the English rule.
   `amper_ui::PluralCategory::of("ru", 21)` returns the category by itself.

## Prepare a font cache

1. Load a font under the alias `body`. Choose 48 for High or 32 for Medium.
2. In an import tool, shape the strings your game uses. Include contextual
   forms and ligatures. Bake each fallback face separately.

   ```rust,ignore
   let atlas = ui.bake_font_atlas("body", 48, &["Play", "office", "سلام"])?;
   let cache = serde_json::to_vec(&atlas)?;
   ```

3. Save the cache with your generated assets. Keep the original font for shaping.
   On startup load that font and call
   `ui.install_font_atlas("body", serde_json::from_slice(&cache)?)?`.
   Rebuild the cache if the font changes. The loader checks its SHA-256 digest.
   Cached pixels stay in CPU memory for reuse after GPU page eviction.
   Missing glyphs are generated on demand.
4. Set `message.set_fallbacks(vec!["arabic".into(), "emoji".into()])`.
   To turn off standard ligatures call
   `message.set_features(&serde_json::json!({"liga": 0}))?`.
   Register the actual faces for bold and italic. Inline images occupy
   one em space and draw as squares. Gradients use coverage glyphs.
   The world number counter keeps its dedicated single-channel field.

## Edit other languages

1. Install fonts for the target scripts on the editor machine. The localization
   panel uses system fallback. Bundle the game fonts separately.
2. Click a translation. Use arrow keys to move, Shift to select and the normal
   copy and paste shortcuts. The native input method handles composition.
3. Add new keys and locale columns in the JSON file and reopen the editor.
   If the file changed while you were typing, copy your draft before closing.
   Saving refuses to overwrite an external edit.

## Scroll a chat log

1. Keep the same paragraph while scrolling. Call `message.set_scroll(y)`
   before drawing it. The offset is in physical pixels. Use `f32::INFINITY`
   to keep the last line visible.
2. Pass the pointer relative to the visible rectangle to `link_at`. It
   accounts for scrolling and animated offsets.
3. Split frequently updated chat into paragraphs. Replacing the markup
   reshapes that entire paragraph. Scrolling reuses its existing lines.

## Translate without a mouse

1. Press F4 to focus the translation dock. Move the first visible row with Up and Down. Use Right to cycle languages.
2. Press Enter to edit that row. Finish any input method composition before saving.
3. Press Enter to save or Escape to discard the draft. Closing with a changed draft asks whether to save it.
