Smoother sound in your clips.

## Fixed

- **Choppy sound in clips.** Every clip had a short dip in the sound every 4 seconds, where the pieces of the recording meet, plus small jumps in time. The pieces now overlap and are joined where both sound clean, placed by their time, so the sound plays through smoothly and stays in step with the picture.
- **Crackles at the start of a recording.** A sound source that started slightly late left a tiny gap every 10 ms for up to a second. Revka now waits until a little sound has built up before using it.
- **Separate tracks in the player.** Clips with separate sound tracks play the mix until you change a track's volume, so they are always in step. Once you do, the tracks start together with the picture instead of falling behind and jumping back.

## Install

Download `Revka-1.0.1-win64.zip`, unzip it anywhere (keep the `tools` folder next to `Revka.exe`) and run `Revka.exe`. Windows may say the publisher is unknown, as Revka isn't code-signed yet: choose **More info**, then **Run anyway**. If you already have Revka, it updates itself from Settings › Updates.
