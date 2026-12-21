#!/usr/bin/env python3
"""
Builds every program icon of AUTEVICO Bureau Mails from the artwork in
assets/icon.svg (the rounded square with the letter symbol and the "M").

Each operating system gets the shape it expects:
  - Windows (.ico) and Linux (PNG): the rounded square as drawn
  - macOS (.icns): the rounded square on Apple's icon grid (824 of 1024
    pixels, centred, with a soft shadow), as macOS 11+ icons are drawn
  - iOS/iPadOS: a full square without transparency (iOS rounds the corners)
  - Android: adaptive icon = gradient background + symbol in the safe zone,
    plus the legacy square and round launcher icons
  - tray: the colour icon (Windows/Linux) and a black template image (macOS)

Needs rsvg-convert (librsvg), ImageMagick and png2icns (icnsutils).
Run from the repository root: python3 scripts/make-icons.py
"""
import os, subprocess, pathlib, shutil

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / 'src-tauri' / 'icons'
TMP = ROOT / 'target-icons'

# Artwork (coordinates of the original drawing, 10000 x 10000 units).
GRADIENT = '''<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="1460.67" y1="1468.27" x2="8531.73" y2="8539.33">
  <stop offset="0" stop-color="#003399"/><stop offset="1" stop-color="#0066CC"/></linearGradient>'''
ROUNDED = 'M2496.2 10003.8c-1380.71,0 -2500,-1119.29 -2500,-2500l0 -5000c0,-1380.71 1119.29,-2500 2500,-2500l5000 0c1380.71,0 2500,1119.29 2500,2500l0 5000c0,1380.71 -1119.29,2500 -2500,2500l-5000 0z'
LETTER = 'M996.2 2503.8l3500 0 0 5000 -3500 0 0 -5000zm1000 2500l625 -625 -500 -500 -625 -625 0 3500 625 -625 500 -500 -625 -625zm750 -750l500 -500 750 -750 -2500 0 750 750 500 500zm1250 -750l-500 500 -1000 1000 1000 1000 500 500 0 -3000zm0 3500l-750 -750 -500 -500 -500 500 -750 750 2500 0z'
EM = '5496.2,2503.8 6296.2,2503.8 6296.2,2503.81 6771.2,3453.8 7246.2,4403.81 7721.2,3453.8 8196.2,2503.81 8196.2,2503.8 8996.2,2503.8 8996.2,2503.81 8996.2,7503.8 8196.2,7503.8 8196.2,4103.8 8121.2,4253.8 7246.2,6003.81 6371.2,4253.8 6296.2,4103.8 6296.2,7503.8 5496.2,7503.8 5496.2,2503.81'

def symbol(fill='#fff', scale=1.0):
    """The letter symbol and the M, scaled around the centre."""
    t = f'translate(5000 5000) scale({scale}) translate(-4996.2 -5003.8)'
    return f'<g transform="{t}" fill="{fill}"><path d="{LETTER}"/><polygon points="{EM}"/></g>'

def svg(body, defs=GRADIENT, view='0 0 10000 10000'):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}"><defs>{defs}</defs>{body}</svg>'

VARIANTS = {
    # Windows, Linux, in-app: as drawn.
    'standard': svg(f'<g transform="translate(3.8 -3.8)"><path fill="url(#g)" d="{ROUNDED}"/></g>{symbol()}'),
    # macOS: 824/1024 of the canvas, shadow below.
    'macos': svg(
        '<g transform="translate(5000 5000) scale(0.8047) translate(-5000 -5000)">'
        f'<g transform="translate(3.8 156.2)" opacity="0.28" filter="url(#s)"><path d="{ROUNDED}"/></g>'
        f'<g transform="translate(3.8 -3.8)"><path fill="url(#g)" d="{ROUNDED}"/></g>{symbol()}</g>',
        defs=GRADIENT + '<filter id="s" x="-10%" y="-10%" width="120%" height="120%"><feGaussianBlur stdDeviation="140"/></filter>'),
    # iOS/iPadOS: opaque full square; the system rounds the corners.
    'ios': svg(f'<rect width="10000" height="10000" fill="url(#g)"/>{symbol()}'),
    # Android adaptive icon layers (108 dp canvas, 66 dp safe circle).
    'android-fg': svg(symbol(scale=0.5)),
    'android-bg': svg('<rect width="10000" height="10000" fill="url(#g)"/>'),
    'android-legacy': svg(f'<g transform="translate(5000 5000) scale(0.92) translate(-5000 -5000)"><g transform="translate(3.8 -3.8)"><path fill="url(#g)" d="{ROUNDED}"/></g>{symbol()}</g>'),
    'android-round': svg(f'<circle cx="5000" cy="5000" r="4600" fill="url(#g)"/>{symbol(scale=0.72)}'),
    # Tray: macOS template (black, the system tints it); colour elsewhere.
    'tray-template': svg(symbol(fill='#000', scale=1.15)),
}

def run(*a):
    subprocess.run(a, check=True)

def png(name, size, dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    run('rsvg-convert', '-w', str(size), '-h', str(size), str(TMP / f'{name}.svg'), '-o', str(dest))

def main():
    TMP.mkdir(exist_ok=True)
    for n, s in VARIANTS.items():
        (TMP / f'{n}.svg').write_text(s)
    (ROOT / 'assets' / 'icon.svg').write_text(VARIANTS['standard'])
    # Linux / Tauri defaults
    for size, file in [(32, '32x32.png'), (64, '64x64.png'), (128, '128x128.png'), (256, '128x128@2x.png'), (512, 'icon.png')]:
        png('standard', size, OUT / file)
    for size in (16, 24, 48, 256, 1024):
        png('standard', size, TMP / f'std-{size}.png')
    # Windows .ico (16 … 256) and Store logos
    ico = [TMP / f'ico-{s}.png' for s in (16, 24, 32, 48, 64, 128, 256)]
    for s, f in zip((16, 24, 32, 48, 64, 128, 256), ico):
        png('standard', s, f)
    run('convert', *map(str, ico), str(OUT / 'icon.ico'))
    for s, f in [(30, 'Square30x30Logo.png'), (44, 'Square44x44Logo.png'), (71, 'Square71x71Logo.png'), (89, 'Square89x89Logo.png'),
                 (107, 'Square107x107Logo.png'), (142, 'Square142x142Logo.png'), (150, 'Square150x150Logo.png'),
                 (284, 'Square284x284Logo.png'), (310, 'Square310x310Logo.png'), (50, 'StoreLogo.png')]:
        png('standard', s, OUT / f)
    # macOS .icns
    mac = []
    for s in (16, 32, 128, 256, 512, 1024):
        f = TMP / f'mac-{s}.png'
        png('macos', s, f)
        mac.append(f)
    run('png2icns', str(OUT / 'icon.icns'), *map(str, mac))
    # iOS (AppIcon set; the sizes Xcode asks for)
    ios = OUT / 'ios'
    for base, scales in [(20, (1, 2, 3)), (29, (1, 2, 3)), (40, (1, 2, 3)), (60, (2, 3)), (76, (1, 2)), (83.5, (2,))]:
        for k in scales:
            px = int(round(base * k))
            label = ('%g' % base)
            png('ios', px, ios / f'AppIcon-{label}x{label}@{k}x.png')
    png('ios', 1024, ios / 'AppIcon-512@2x.png')
    # Android mipmaps
    android = OUT / 'android'
    for dpi, legacy, adaptive in [('mdpi', 48, 108), ('hdpi', 72, 162), ('xhdpi', 96, 216), ('xxhdpi', 144, 324), ('xxxhdpi', 192, 432)]:
        d = android / f'mipmap-{dpi}'
        png('android-legacy', legacy, d / 'ic_launcher.png')
        png('android-round', legacy, d / 'ic_launcher_round.png')
        png('android-fg', adaptive, d / 'ic_launcher_foreground.png')
        png('android-bg', adaptive, d / 'ic_launcher_background.png')
    xml = ('<?xml version="1.0" encoding="utf-8"?>\n<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n'
           '  <background android:drawable="@mipmap/ic_launcher_background"/>\n  <foreground android:drawable="@mipmap/ic_launcher_foreground"/>\n'
           '  <monochrome android:drawable="@mipmap/ic_launcher_foreground"/>\n</adaptive-icon>\n')
    (android / 'mipmap-anydpi-v26').mkdir(parents=True, exist_ok=True)
    (android / 'mipmap-anydpi-v26' / 'ic_launcher.xml').write_text(xml)
    (android / 'mipmap-anydpi-v26' / 'ic_launcher_round.xml').write_text(xml)
    # Tray
    png('standard', 32, OUT / 'tray.png')
    png('tray-template', 22, OUT / 'trayTemplate.png')
    png('tray-template', 44, OUT / 'trayTemplate@2x.png')
    # In-app icon (start window, about)
    png('standard', 256, ROOT / 'ui' / 'icon.png')
    shutil.copy(TMP / 'standard.svg', ROOT / 'ui' / 'icon.svg')
    shutil.rmtree(TMP)

if __name__ == '__main__':
    main()
