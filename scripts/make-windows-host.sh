#!/bin/sh
# Cross-build the Windows host and zip it, together with our own ffmpeg. Needs
# the x86_64-pc-windows-gnu Rust target and what make-windows-ffmpeg.sh needs.
set -eu
cd "$(dirname "$0")/.."
# The Windows target belongs to rustup's toolchain, not to another one.
PATH="$HOME/.cargo/bin:$PATH"
sh scripts/make-windows-ffmpeg.sh
cargo build --release --target x86_64-pc-windows-gnu -p sr-host
out=dist/Fernlicht-Host
rm -rf "$out"
mkdir -p "$out"
cp target/x86_64-pc-windows-gnu/release/fernlicht-host.exe "$out/Fernlicht-Host.exe"
launcher() {
    printf '@echo off\r\nstart "" "%%~dp0Fernlicht-Host.exe" --level %s\r\n' "$2" > "$out/Fernlicht-Host-$1.cmd"
}
launcher Qualitaet quality
launcher Sparsam saving
launcher Ultrasparsam ultra
launcher Extrem-sparsam extreme
cp target/ffmpeg/fernlicht-ffmpeg.exe "$out/"
# What ffmpeg's licence asks for: its text, and all it takes to build the same.
mkdir "$out/ffmpeg-Lizenz"
cp target/ffmpeg/source/COPYING.LGPLv2.1 scripts/ffmpeg-fernlicht.patch \
    scripts/make-windows-ffmpeg.sh "$out/ffmpeg-Lizenz/"
# Notepad wants CRLF line endings; the BOM makes it show umlauts right.
crlf() { { printf '\357\273\277'; awk '{ printf "%s\r\n", $0 }'; } > "$1"; }
crlf "$out/LIESMICH.txt" <<'TXT'
Fernlicht Host für Windows 10/11

1. Den Ordner dorthin legen, wo er bleiben soll, dann Fernlicht-Host.exe starten.
   Warnt Windows vor einer unbekannten App: "Weitere Informationen", dann
   "Trotzdem ausführen". Das Programm ist nicht signiert.
2. Fragt die Windows-Firewall: Zugriff für "Private Netzwerke" erlauben.
3. Nur bei AMD und Intel: Steht im Fenster "ffmpeg fehlt", einmal auf "ffmpeg
   installieren" klicken. Für NVIDIA liegt alles bei (fernlicht-ffmpeg.exe).
4. Adresse und Schlüssel aus dem Fenster einmal in der Fernlicht-App eingeben
   (Mac, Android-Handy oder Tablet).

Verbunden ist immer nur ein Gerät. In der App eines zweiten steht dann, dass der PC
besetzt ist. Dort lässt er sich mit "Übernehmen" holen, das erste wird getrennt.

Das Kreuz schließt nur das Fenster. Der Host läuft weiter, das Symbol neben der
Uhr öffnet das Fenster wieder. "Beenden" beendet ihn.

"Mit Windows starten" startet den Host bei jeder Anmeldung, ohne Fenster.

Controller brauchen einmal "Controller-Treiber installieren". Danach in der App
neu verbinden.

Auflösung, Bildrate und Datenverbrauch stellt man in der App ein, während das Bild
läuft. Mehr Bilder pro Sekunde, als der Monitor am PC anzeigt, gibt es nicht. Reicht
das Netz einmal nicht, wird das Bild von selbst gröber, damit es flüssig bleibt, und
danach wieder schärfer.

Beim Datenverbrauch gibt es fünf Stufen und einen VPN-Sparmodus.

    Qualität         Schärfere Bewegung, mehr Daten
    Ausgewogen       Die Mitte
    Sparsam          Weniger Daten, bewegte Details werden weicher
    Ultrasparsam     Für unterwegs: höchstens 30 Bilder pro Sekunde, gröber
    Extrem sparsam   Höchstens 20 Bilder pro Sekunde, deutlich gröber
    VPN-Sparmodus    Bis 360p bei 8 Bildern pro Sekunde, langsamere Mausbewegungen

Für den Alltag über VPN empfiehlt sich "Automatisch". Erkennt die App eine
langsame Verbindung mit hoher Latenz, begrenzt sie das Bild auf bis zu 720p
bei 24 Bildern pro Sekunde. Den VPN-Sparmodus wählt man bei Bedarf selbst.

Steht der Datenverbrauch in der App auf "Automatisch", muss man nichts tun. Der Host
prüft laufend, was die Verbindung schafft, und wechselt selbst die Stufe, ohne dass
das Bild stehen bleibt. Im Mobilfunk und am Hotspot eines Handys nimmt er höchstens
"Ultrasparsam". Will das Gerät Daten sparen (Datensparmodus am Mac, Datensparen bei
Android), nimmt er "Extrem sparsam". Das braucht den mitgelieferten NVIDIA-Encoder.
Bei anderen Grafikkarten wählt man die Stufe in der App selbst, dann setzt das Bild
beim Wechsel kurz aus. Dort und bei einer festen Stufe passt sich nur noch die
Bildschärfe an die Verbindung an.

Eine Stufe oder Datenrate, die in der App gewählt ist, hat Vorrang. Für ältere Apps
ohne diese Auswahl lässt sich die Stufe am PC festlegen: den Host mit "Beenden"
schließen und eine der Dateien Fernlicht-Host-....cmd starten. Dauerhaft, auch mit
"Mit Windows starten", geht es in %APPDATA%\superremote\srhost.conf mit einer dieser
Zeilen. Fehlt die Datei, einfach anlegen. Der Standard ist "level = auto".

    level = quality
    level = balanced
    level = saving
    level = ultra
    level = extreme

Grafikkarte: Der Host erkennt sie und benutzt ihren Video-Encoder (NVIDIA NVENC,
AMD AMF, Intel Quick Sync). Welcher läuft, steht im Fenster. Steht dort
"Prozessor", den Grafiktreiber aktualisieren (NVIDIA: 570 oder neuer), bei AMD und
Intel auch ffmpeg:
    winget upgrade --id Gyan.FFmpeg
AMD braucht ffmpeg 8.0 oder neuer, damit das Bild im Grafikspeicher bleibt.

Als Administrator starten hilft, wenn ein Spiel die Grafikkarte voll auslastet und
das Bild ruckelt. Es ist auch nötig, um Fenster mit Administratorrechten zu steuern.

Der Schlüssel liegt in %APPDATA%\Fernlicht\host-key.txt und bleibt gleich.
Löschen erzeugt beim nächsten Start einen neuen.

fernlicht-ffmpeg.exe ist FFmpeg 9.1 (https://ffmpeg.org) mit einer kleinen Änderung,
unter der LGPL 2.1. Lizenz, Änderung und Bauanleitung: Ordner ffmpeg-Lizenz.
TXT
rm -f dist/Fernlicht-Host-Windows.zip
(cd dist && zip -qr Fernlicht-Host-Windows.zip Fernlicht-Host)
ls -lh dist/Fernlicht-Host-Windows.zip
