# The Mac disk image's window, for dmgbuild (scripts/make-macos-app.sh runs it):
#   dmgbuild -s installer/macos/dmg-settings.py -D app=dist-macos/Prammm.app Prammm out.dmg
# The background comes from assets/make-dmg-background.js; the @2x file next to it is used too.
import os.path

app = defines["app"]  # noqa: F821 (dmgbuild provides it)

format = "UDZO"
files = [app]
symlinks = {"Applications": "/Applications"}
icon = os.path.join(app, "Contents/Resources/prammm.icns")
background = "installer/macos/dmg-background.png"

# 440 points of background plus the title bar.
window_rect = ((200, 160), (660, 468))
default_view = "icon-view"
icon_size = 128
text_size = 14
# The centre of each icon.
icon_locations = {
    "Prammm.app": (150, 200),
    "Applications": (510, 200),
}
