# How to translate TorrBoost

[Русский](README.ru.md)

All texts are in this folder, one file per language: `en.txt` is English, `ru.txt` is Russian. You only need a text editor, Notepad will do.

## Make a new language

1. Copy `en.txt` and name the copy after the language code: `de.txt` for German, `uk.txt` for Ukrainian, `pt-BR.txt` for Brazilian Portuguese.
2. In the `[language]` section write the name of the language as its speakers write it: `name = Deutsch`.
3. Translate what is to the right of `=`. Leave the name on the left as it is.
4. Save the file as UTF-8. In Notepad it is chosen in the “Save as” window.

```
# Button: load the beginning of the file in advance.
early = Preload
```

A line that starts with `#` is a note for you, nobody sees it on screen.

## What to keep

- **Words in braces**: `{1}`, `{size}`. The program puts a number or a name there. You may move them within the sentence, but do not remove or translate them.
- **`\n`** is a line break.
- **Values from the settings file** in the hints of `[settings]`: `home`, `auto`, `all`, `yes`, `no`. People type them exactly like this.
- **In the `[bot]` section**: emoji, commands such as `/list`, and tags such as `<b>…</b>` and `&lt;`.
- **On the page** do not use `<`, `>`, `&` and straight quotes `"`. Use the quotes of your language: “ ”, « », „ “.

You do not have to translate everything. If a line is empty or missing, the English text is shown. Start with `[page]`: it has the buttons and labels people see most.

## See your translation right away

No need to build the program. Put the file into the `lang` folder next to `torrserver.conf`; create the folder if it does not exist. Reload the page and choose the language in Settings, group “This page”. After each edit just reload the page.

A file added this way changes only the web page. The Telegram bot, the Windows icon, the Android app, `--help`, the Linux installer and server errors get the language when it is built into the program.

## Get it into the program

Send the file as a pull request or attach it to an issue: https://github.com/rustynail1355/torrboost. No code changes are needed. If you build the program yourself, put the file into `rust/lang` and run the usual build: it picks up the language on its own. `./build.sh test` checks that no words in braces are lost. The Linux installer keeps its own copy of the `[install]` texts, update it with `LANG_FIX=1 cargo test -p ts-lang installer`.
