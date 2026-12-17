#!/usr/bin/env python3
"""Generate procedural SVG & PNG Discord Activity assets for navi-rs."""

import math
import subprocess
from pathlib import Path

WIDTH = 1024
HEIGHT = 576
OUT_DIR = Path(__file__).resolve().parent


def generate_background_svg() -> str:
    """Grid-view background: artwork clustered strictly around edges, clean dark center."""
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}">',
        "<defs>",
        # Subtle center-preserving dark base
        '<radialGradient id="bg-base" cx="50%" cy="50%" r="72%">',
        '  <stop offset="0%" stop-color="#1e1f22"/>',
        '  <stop offset="62%" stop-color="#1b1c20"/>',
        '  <stop offset="100%" stop-color="#131418"/>',
        "</radialGradient>",
        # Corner glows
        '<radialGradient id="glow-blurple" cx="50%" cy="50%" r="50%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.30"/>',
        '  <stop offset="55%" stop-color="#5865f2" stop-opacity="0.08"/>',
        '  <stop offset="100%" stop-color="#5865f2" stop-opacity="0"/>',
        "</radialGradient>",
        '<radialGradient id="glow-teal" cx="50%" cy="50%" r="50%">',
        '  <stop offset="0%" stop-color="#23a55a" stop-opacity="0.22"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.06"/>',
        '  <stop offset="100%" stop-color="#38bdf8" stop-opacity="0"/>',
        "</radialGradient>",
        '<linearGradient id="bar-left" x1="0%" y1="0%" x2="100%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.65"/>',
        '  <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.08"/>',
        "</linearGradient>",
        '<linearGradient id="bar-right" x1="100%" y1="0%" x2="0%" y2="0%">',
        '  <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.60"/>',
        '  <stop offset="100%" stop-color="#5865f2" stop-opacity="0.08"/>',
        "</linearGradient>",
        '<linearGradient id="wave-edge" x1="0%" y1="0%" x2="100%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.55"/>',
        '  <stop offset="50%" stop-color="#38bdf8" stop-opacity="0.35"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.55"/>',
        "</linearGradient>",
        "</defs>",
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="url(#bg-base)"/>',
        # Corner ambient glows
        '<circle cx="40" cy="40" r="280" fill="url(#glow-blurple)"/>',
        f'<circle cx="{WIDTH - 40}" cy="{HEIGHT - 40}" r="290" fill="url(#glow-teal)"/>',
        f'<circle cx="{WIDTH - 20}" cy="30" r="210" fill="url(#glow-blurple)"/>',
        f'<circle cx="30" cy="{HEIGHT - 20}" r="220" fill="url(#glow-teal)"/>',
    ]

    # Subtle dot matrix only near edges (fade out in center)
    cx, cy = WIDTH / 2, HEIGHT / 2
    parts.append('<g fill="#949ba4">')
    for gx in range(24, WIDTH, 32):
        for gy in range(24, HEIGHT, 32):
            nx = (gx - cx) / (WIDTH * 0.48)
            ny = (gy - cy) / (HEIGHT * 0.48)
            dist = math.hypot(nx, ny)
            if dist > 0.72:
                opacity = min(0.18, (dist - 0.72) * 0.35)
                parts.append(f'  <circle cx="{gx}" cy="{gy}" r="1.1" fill-opacity="{opacity:.3f}"/>')
    parts.append("</g>")

    # Top-left & bottom-right concentric vinyl arcs (strictly corner-anchored)
    for idx, r in enumerate(range(70, 250, 22)):
        op = max(0.06, 0.26 - idx * 0.025)
        dash = ' stroke-dasharray="6 8"' if idx % 2 == 1 else ""
        color = "#5865f2" if idx % 2 == 0 else "#38bdf8"
        parts.append(
            f'<circle cx="-20" cy="-20" r="{r}" fill="none" stroke="{color}" '
            f'stroke-width="1.5" stroke-opacity="{op:.2f}"{dash}/>'
        )
        parts.append(
            f'<circle cx="{WIDTH + 20}" cy="{HEIGHT + 20}" r="{r}" fill="none" stroke="{color}" '
            f'stroke-width="1.5" stroke-opacity="{op:.2f}"{dash}/>'
        )

    # Left and right edge horizontal spectrum bars (staying within 130px of edges)
    bar_count = 26
    bar_h = 6
    gap = 12
    start_y = (HEIGHT - (bar_count - 1) * gap) / 2
    for i in range(bar_count):
        y = start_y + i * gap
        t = i / (bar_count - 1)
        # Envelope: taller near middle-edges, tapering at very top/bottom
        env = math.sin(t * math.pi) ** 0.75
        w_left = 18 + env * (55 + 32 * math.sin(i * 0.9) + 18 * math.cos(i * 1.7))
        w_right = 18 + env * (55 + 32 * math.cos(i * 0.85) + 18 * math.sin(i * 1.6))
        parts.append(
            f'<rect x="0" y="{y:.1f}" width="{w_left:.1f}" height="{bar_h}" rx="3" fill="url(#bar-left)"/>'
        )
        parts.append(
            f'<rect x="{WIDTH - w_right:.1f}" y="{y:.1f}" width="{w_right:.1f}" height="{bar_h}" rx="3" fill="url(#bar-right)"/>'
        )

    # Top and bottom edge subtle waveforms (within 52px of top/bottom borders)
    for edge_y, sign in [(28, 1), (HEIGHT - 28, -1)]:
        for layer, (amp, freq, phase, op, sw) in enumerate([
            (14, 0.022, 0.0, 0.42, 2.0),
            (9, 0.035, 1.4, 0.25, 1.3),
        ]):
            pts = []
            for x in range(0, WIDTH + 1, 8):
                # Attenuate slightly in the very center horizontal band
                center_fade = 0.35 + 0.65 * (abs(x - cx) / cx) ** 1.3
                y = edge_y + sign * amp * center_fade * math.sin(x * freq + phase)
                pts.append(f"{x},{y:.1f}")
            parts.append(
                f'<polyline points="{" ".join(pts)}" fill="none" stroke="url(#wave-edge)" '
                f'stroke-width="{sw}" stroke-opacity="{op}" stroke-linecap="round"/>'
            )

    # Crisp corner frame brackets
    bracket = 28
    pad = 18
    parts.append('<g stroke="#5865f2" stroke-width="2" stroke-opacity="0.45" fill="none" stroke-linecap="round">')
    parts.append(f'  <path d="M {pad} {pad + bracket} L {pad} {pad} L {pad + bracket} {pad}"/>')
    parts.append(f'  <path d="M {WIDTH - pad - bracket} {pad} L {WIDTH - pad} {pad} L {WIDTH - pad} {pad + bracket}"/>')
    parts.append(f'  <path d="M {pad} {HEIGHT - pad - bracket} L {pad} {HEIGHT - pad} L {pad + bracket} {HEIGHT - pad}"/>')
    parts.append(f'  <path d="M {WIDTH - pad - bracket} {HEIGHT - pad} L {WIDTH - pad} {HEIGHT - pad} L {WIDTH - pad} {HEIGHT - pad - bracket}"/>')
    parts.append("</g>")

    parts.append("</svg>")
    return "\n".join(parts)


def generate_cover_art_svg() -> str:
    """Activity Shelf Cover Art: crisp 'navi-rs' title + procedural music/waveform art."""
    cx, cy = WIDTH / 2, HEIGHT / 2
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}">',
        "<defs>",
        '<linearGradient id="cover-bg" x1="0%" y1="0%" x2="100%" y2="100%">',
        '  <stop offset="0%" stop-color="#14161b"/>',
        '  <stop offset="50%" stop-color="#1e1f26"/>',
        '  <stop offset="100%" stop-color="#151821"/>',
        "</linearGradient>",
        '<radialGradient id="center-glow" cx="50%" cy="46%" r="52%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.32"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.10"/>',
        '  <stop offset="100%" stop-color="#1e1f22" stop-opacity="0"/>',
        "</radialGradient>",
        '<radialGradient id="teal-glow" cx="76%" cy="28%" r="40%">',
        '  <stop offset="0%" stop-color="#23a55a" stop-opacity="0.22"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0"/>',
        "</radialGradient>",
        '<linearGradient id="wave-grad" x1="0%" y1="0%" x2="100%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.15"/>',
        '  <stop offset="28%" stop-color="#5865f2" stop-opacity="0.85"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.90"/>',
        '  <stop offset="80%" stop-color="#23a55a" stop-opacity="0.75"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.15"/>',
        "</linearGradient>",
        '<linearGradient id="eq-grad" x1="0%" y1="100%" x2="0%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.08"/>',
        '  <stop offset="55%" stop-color="#5865f2" stop-opacity="0.38"/>',
        '  <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.65"/>',
        "</linearGradient>",
        '<linearGradient id="disc-grad" x1="0%" y1="0%" x2="100%" y2="100%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.45"/>',
        '  <stop offset="50%" stop-color="#38bdf8" stop-opacity="0.25"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.40"/>',
        "</linearGradient>",
        "</defs>",
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="url(#cover-bg)"/>',
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="url(#center-glow)"/>',
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="url(#teal-glow)"/>',
    ]

    # Subtle background dot grid
    parts.append('<g fill="#949ba4">')
    for gx in range(32, WIDTH, 36):
        for gy in range(32, HEIGHT, 36):
            parts.append(f'  <circle cx="{gx}" cy="{gy}" r="1" fill-opacity="0.09"/>')
    parts.append("</g>")

    # Centered geometric vinyl / audio radar rings behind the title
    disc_y = cy - 18
    for idx, r in enumerate([95, 130, 165, 200, 238, 276]):
        op = max(0.08, 0.30 - idx * 0.035)
        dash = ' stroke-dasharray="10 10"' if idx % 2 == 1 else ""
        parts.append(
            f'<circle cx="{cx}" cy="{disc_y}" r="{r}" fill="none" stroke="url(#disc-grad)" '
            f'stroke-width="1.6" stroke-opacity="{op:.2f}"{dash}/>'
        )

    # Radial spectrum ticks around outer ring (r=238)
    parts.append('<g stroke-linecap="round">')
    num_ticks = 72
    for i in range(num_ticks):
        angle = (2 * math.pi * i) / num_ticks
        tick_len = 8 + 16 * abs(math.sin(i * 0.45) * math.cos(i * 0.25))
        r1 = 238
        r2 = r1 + tick_len
        x1 = cx + r1 * math.cos(angle)
        y1 = disc_y + r1 * math.sin(angle)
        x2 = cx + r2 * math.cos(angle)
        y2 = disc_y + r2 * math.sin(angle)
        color = "#5865f2" if i % 2 == 0 else "#38bdf8"
        parts.append(
            f'  <line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" '
            f'stroke="{color}" stroke-width="2" stroke-opacity="0.32"/>'
        )
    parts.append("</g>")

    # Bottom procedural equalizer bars across width
    eq_bars = 56
    bar_w = 10
    step = WIDTH / eq_bars
    for i in range(eq_bars):
        x = i * step + (step - bar_w) / 2
        t = i / (eq_bars - 1)
        env = math.sin(t * math.pi) ** 0.65
        h = 22 + env * (75 + 48 * abs(math.sin(i * 0.55)) + 28 * abs(math.cos(i * 1.15)))
        y = HEIGHT - h
        parts.append(
            f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w}" height="{h:.1f}" rx="4" fill="url(#eq-grad)"/>'
        )

    # Sweeping multi-layered procedural audio waveforms
    wave_y = HEIGHT - 135
    for layer, (amp, freq, phase, sw, op) in enumerate([
        (34, 0.014, 0.0, 2.8, 0.78),
        (22, 0.022, 1.3, 2.0, 0.52),
        (14, 0.031, 2.5, 1.4, 0.35),
    ]):
        pts = []
        for x in range(0, WIDTH + 1, 6):
            env = math.sin((x / WIDTH) * math.pi) ** 0.5
            y = wave_y + amp * env * math.sin(x * freq + phase)
            pts.append(f"{x},{y:.1f}")
        parts.append(
            f'<polyline points="{" ".join(pts)}" fill="none" stroke="url(#wave-grad)" '
            f'stroke-width="{sw}" stroke-opacity="{op}" stroke-linecap="round"/>'
        )

    # Title lockup card (subtle dark backdrop for maximum contrast)
    card_w, card_h = 540, 176
    card_x, card_y = cx - card_w / 2, disc_y - card_h / 2
    parts.append(
        f'<rect x="{card_x}" y="{card_y}" width="{card_w}" height="{card_h}" rx="22" '
        f'fill="#18191e" fill-opacity="0.82" stroke="#3f4147" stroke-width="1.5"/>'
    )

    # Brand dot + "navi-rs" title
    # Approximate horizontal centering of [dot + gap + "navi-rs"]
    parts.append(
        f'<circle cx="{cx - 176}" cy="{disc_y - 14}" r="14" fill="#5865f2"/>'
        f'<circle cx="{cx - 176}" cy="{disc_y - 14}" r="22" fill="#5865f2" fill-opacity="0.22"/>'
    )
    parts.append(
        f'<text x="{cx + 18}" y="{disc_y + 11}" text-anchor="middle" '
        f'font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="78" font-weight="800" '
        f'letter-spacing="-2" fill="#f2f3f5">navi-rs</text>'
    )

    # Subtitle pill
    parts.append(
        f'<text x="{cx}" y="{disc_y + 52}" text-anchor="middle" '
        f'font-family="DejaVu Sans Mono, Liberation Mono, monospace" font-size="16" font-weight="600" '
        f'letter-spacing="3.5" fill="#949ba4">NAVIDROME  •  DISCORD ACTIVITY</text>'
    )

    parts.append("</svg>")
    return "\n".join(parts)


def generate_icon_svg(width: int = 1024, height: int = 1024) -> str:
    """Discord App Icon (1024x1024, 1:1): bold centered vinyl/waveform emblem."""
    cx, cy = width / 2, height / 2
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        "<defs>",
        '<radialGradient id="icon-bg" cx="50%" cy="46%" r="70%">',
        '  <stop offset="0%" stop-color="#20222a"/>',
        '  <stop offset="58%" stop-color="#181920"/>',
        '  <stop offset="100%" stop-color="#111216"/>',
        "</radialGradient>",
        '<radialGradient id="icon-glow-blurple" cx="38%" cy="36%" r="55%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.38"/>',
        '  <stop offset="55%" stop-color="#5865f2" stop-opacity="0.10"/>',
        '  <stop offset="100%" stop-color="#5865f2" stop-opacity="0"/>',
        "</radialGradient>",
        '<radialGradient id="icon-glow-teal" cx="70%" cy="70%" r="50%">',
        '  <stop offset="0%" stop-color="#23a55a" stop-opacity="0.26"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.08"/>',
        '  <stop offset="100%" stop-color="#38bdf8" stop-opacity="0"/>',
        "</radialGradient>",
        '<linearGradient id="icon-ring-grad" x1="0%" y1="0%" x2="100%" y2="100%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.85"/>',
        '  <stop offset="50%" stop-color="#38bdf8" stop-opacity="0.75"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.80"/>',
        "</linearGradient>",
        '<linearGradient id="icon-bar-grad" x1="0%" y1="100%" x2="0%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2"/>',
        '  <stop offset="55%" stop-color="#38bdf8"/>',
        '  <stop offset="100%" stop-color="#f2f3f5"/>',
        "</linearGradient>",
        '<linearGradient id="icon-wave-grad" x1="0%" y1="0%" x2="100%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.25"/>',
        '  <stop offset="30%" stop-color="#5865f2" stop-opacity="0.95"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.95"/>',
        '  <stop offset="80%" stop-color="#23a55a" stop-opacity="0.85"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.25"/>',
        "</linearGradient>",
        "</defs>",
        f'<rect width="{width}" height="{height}" fill="url(#icon-bg)"/>',
        f'<rect width="{width}" height="{height}" fill="url(#icon-glow-blurple)"/>',
        f'<rect width="{width}" height="{height}" fill="url(#icon-glow-teal)"/>',
    ]

    # Subtle dot matrix
    parts.append('<g fill="#949ba4">')
    for gx in range(32, width, 44):
        for gy in range(32, height, 44):
            parts.append(f'  <circle cx="{gx}" cy="{gy}" r="1.4" fill-opacity="0.09"/>')
    parts.append("</g>")

    # Concentric vinyl / radar rings (kept inside circular safe area r <= 430)
    for idx, r in enumerate([215, 265, 315, 365, 415]):
        op = max(0.10, 0.34 - idx * 0.045)
        dash = ' stroke-dasharray="14 14"' if idx % 2 == 1 else ""
        parts.append(
            f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="none" stroke="url(#icon-ring-grad)" '
            f'stroke-width="2.5" stroke-opacity="{op:.2f}"{dash}/>'
        )

    # Radial spectrum ticks around r=365
    parts.append('<g stroke-linecap="round">')
    num_ticks = 64
    for i in range(num_ticks):
        angle = (2 * math.pi * i) / num_ticks
        tick_len = 12 + 28 * abs(math.sin(i * 0.5) * math.cos(i * 0.25))
        r1 = 365
        r2 = r1 + tick_len
        x1 = cx + r1 * math.cos(angle)
        y1 = cy + r1 * math.sin(angle)
        x2 = cx + r2 * math.cos(angle)
        y2 = cy + r2 * math.sin(angle)
        color = "#5865f2" if i % 2 == 0 else "#38bdf8"
        parts.append(
            f'  <line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" '
            f'stroke="{color}" stroke-width="3.5" stroke-opacity="0.45"/>'
        )
    parts.append("</g>")

    # Sweeping waveform across middle behind center disc
    for amp, freq, phase, sw, op in [
        (58, 0.014, 0.2, 5.0, 0.72),
        (36, 0.022, 1.5, 3.2, 0.45),
    ]:
        pts = []
        for x in range(64, width - 64 + 1, 8):
            t = (x - 64) / (width - 128)
            env = math.sin(t * math.pi) ** 0.7
            y = cy + amp * env * math.sin(x * freq + phase)
            pts.append(f"{x},{y:.1f}")
        parts.append(
            f'<polyline points="{" ".join(pts)}" fill="none" stroke="url(#icon-wave-grad)" '
            f'stroke-width="{sw}" stroke-opacity="{op}" stroke-linecap="round"/>'
        )

    # Central dark medallion with crisp border
    parts.append(
        f'<circle cx="{cx}" cy="{cy}" r="184" fill="#16171d" fill-opacity="0.94" '
        f'stroke="url(#icon-ring-grad)" stroke-width="4"/>'
    )
    parts.append(
        f'<circle cx="{cx}" cy="{cy}" r="168" fill="none" stroke="#3f4147" stroke-width="1.5" stroke-opacity="0.7"/>'
    )

    # Bold 7-bar symmetric equalizer inside medallion (reads clearly at small icon sizes)
    bar_heights = [72, 126, 178, 214, 178, 126, 72]
    bar_w = 22
    bar_gap = 14
    total_w = len(bar_heights) * bar_w + (len(bar_heights) - 1) * bar_gap
    start_x = cx - total_w / 2
    for idx, bh in enumerate(bar_heights):
        bx = start_x + idx * (bar_w + bar_gap)
        by = cy - bh / 2
        parts.append(
            f'<rect x="{bx:.1f}" y="{by:.1f}" width="{bar_w}" height="{bh}" rx="11" fill="url(#icon-bar-grad)"/>'
        )

    # Signature blurple accent dot at top-center of medallion ring
    parts.append(
        f'<circle cx="{cx}" cy="{cy - 184}" r="16" fill="#5865f2"/>'
        f'<circle cx="{cx}" cy="{cy - 184}" r="26" fill="#5865f2" fill-opacity="0.28"/>'
    )

    parts.append("</svg>")
    return "\n".join(parts)


def generate_banner_svg(width: int = 680, height: int = 240) -> str:
    """Discord App Banner (680x240, 17:6): compact 'navi-rs' lockup + waveforms."""
    cx, cy = width / 2, height / 2
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        "<defs>",
        '<linearGradient id="banner-bg" x1="0%" y1="0%" x2="100%" y2="100%">',
        '  <stop offset="0%" stop-color="#14161b"/>',
        '  <stop offset="50%" stop-color="#1e1f26"/>',
        '  <stop offset="100%" stop-color="#151821"/>',
        "</linearGradient>",
        '<radialGradient id="banner-center-glow" cx="50%" cy="46%" r="54%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.34"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.10"/>',
        '  <stop offset="100%" stop-color="#1e1f22" stop-opacity="0"/>',
        "</radialGradient>",
        '<radialGradient id="banner-teal-glow" cx="82%" cy="25%" r="42%">',
        '  <stop offset="0%" stop-color="#23a55a" stop-opacity="0.24"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0"/>',
        "</radialGradient>",
        '<linearGradient id="banner-wave-grad" x1="0%" y1="0%" x2="100%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.15"/>',
        '  <stop offset="28%" stop-color="#5865f2" stop-opacity="0.85"/>',
        '  <stop offset="55%" stop-color="#38bdf8" stop-opacity="0.90"/>',
        '  <stop offset="80%" stop-color="#23a55a" stop-opacity="0.75"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.15"/>',
        "</linearGradient>",
        '<linearGradient id="banner-eq-grad" x1="0%" y1="100%" x2="0%" y2="0%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.08"/>',
        '  <stop offset="55%" stop-color="#5865f2" stop-opacity="0.38"/>',
        '  <stop offset="100%" stop-color="#38bdf8" stop-opacity="0.65"/>',
        "</linearGradient>",
        '<linearGradient id="banner-disc-grad" x1="0%" y1="0%" x2="100%" y2="100%">',
        '  <stop offset="0%" stop-color="#5865f2" stop-opacity="0.45"/>',
        '  <stop offset="50%" stop-color="#38bdf8" stop-opacity="0.25"/>',
        '  <stop offset="100%" stop-color="#23a55a" stop-opacity="0.40"/>',
        "</linearGradient>",
        "</defs>",
        f'<rect width="{width}" height="{height}" fill="url(#banner-bg)"/>',
        f'<rect width="{width}" height="{height}" fill="url(#banner-center-glow)"/>',
        f'<rect width="{width}" height="{height}" fill="url(#banner-teal-glow)"/>',
    ]

    # Subtle background dot grid
    parts.append('<g fill="#949ba4">')
    for gx in range(20, width, 24):
        for gy in range(20, height, 24):
            parts.append(f'  <circle cx="{gx}" cy="{gy}" r="0.85" fill-opacity="0.09"/>')
    parts.append("</g>")

    # Centered geometric vinyl / radar rings behind title
    disc_y = cy - 6
    for idx, r in enumerate([58, 80, 102, 126, 150]):
        op = max(0.08, 0.30 - idx * 0.04)
        dash = ' stroke-dasharray="7 7"' if idx % 2 == 1 else ""
        parts.append(
            f'<circle cx="{cx}" cy="{disc_y}" r="{r}" fill="none" stroke="url(#banner-disc-grad)" '
            f'stroke-width="1.3" stroke-opacity="{op:.2f}"{dash}/>'
        )

    # Radial spectrum ticks around r=126
    parts.append('<g stroke-linecap="round">')
    num_ticks = 60
    for i in range(num_ticks):
        angle = (2 * math.pi * i) / num_ticks
        tick_len = 5 + 10 * abs(math.sin(i * 0.45) * math.cos(i * 0.25))
        r1 = 126
        r2 = r1 + tick_len
        x1 = cx + r1 * math.cos(angle)
        y1 = disc_y + r1 * math.sin(angle)
        x2 = cx + r2 * math.cos(angle)
        y2 = disc_y + r2 * math.sin(angle)
        color = "#5865f2" if i % 2 == 0 else "#38bdf8"
        parts.append(
            f'  <line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" '
            f'stroke="{color}" stroke-width="1.5" stroke-opacity="0.34"/>'
        )
    parts.append("</g>")

    # Bottom procedural equalizer bars across width
    eq_bars = 48
    bar_w = 7
    step = width / eq_bars
    for i in range(eq_bars):
        x = i * step + (step - bar_w) / 2
        t = i / (eq_bars - 1)
        env = math.sin(t * math.pi) ** 0.65
        h = 10 + env * (30 + 20 * abs(math.sin(i * 0.55)) + 12 * abs(math.cos(i * 1.15)))
        y = height - h
        parts.append(
            f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w}" height="{h:.1f}" rx="3" fill="url(#banner-eq-grad)"/>'
        )

    # Sweeping multi-layered audio waveforms
    wave_y = height - 54
    for amp, freq, phase, sw, op in [
        (16, 0.020, 0.0, 2.2, 0.78),
        (11, 0.032, 1.3, 1.6, 0.52),
        (7, 0.044, 2.5, 1.1, 0.35),
    ]:
        pts = []
        for x in range(0, width + 1, 5):
            env = math.sin((x / width) * math.pi) ** 0.5
            y = wave_y + amp * env * math.sin(x * freq + phase)
            pts.append(f"{x},{y:.1f}")
        parts.append(
            f'<polyline points="{" ".join(pts)}" fill="none" stroke="url(#banner-wave-grad)" '
            f'stroke-width="{sw}" stroke-opacity="{op}" stroke-linecap="round"/>'
        )

    # Title lockup card
    card_w, card_h = 340, 108
    card_x, card_y = cx - card_w / 2, disc_y - card_h / 2
    parts.append(
        f'<rect x="{card_x}" y="{card_y}" width="{card_w}" height="{card_h}" rx="15" '
        f'fill="#18191e" fill-opacity="0.84" stroke="#3f4147" stroke-width="1.2"/>'
    )

    # Brand dot + "navi-rs" title
    parts.append(
        f'<circle cx="{cx - 108}" cy="{disc_y - 8}" r="8.5" fill="#5865f2"/>'
        f'<circle cx="{cx - 108}" cy="{disc_y - 8}" r="14" fill="#5865f2" fill-opacity="0.22"/>'
    )
    parts.append(
        f'<text x="{cx + 12}" y="{disc_y + 7}" text-anchor="middle" '
        f'font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="46" font-weight="800" '
        f'letter-spacing="-1.2" fill="#f2f3f5">navi-rs</text>'
    )

    # Subtitle
    parts.append(
        f'<text x="{cx}" y="{disc_y + 33}" text-anchor="middle" '
        f'font-family="DejaVu Sans Mono, Liberation Mono, monospace" font-size="10.5" font-weight="600" '
        f'letter-spacing="2.2" fill="#949ba4">NAVIDROME  •  DISCORD ACTIVITY</text>'
    )

    parts.append("</svg>")
    return "\n".join(parts)


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    specs = [
        ("background", generate_background_svg(), WIDTH, HEIGHT),
        ("cover-art", generate_cover_art_svg(), WIDTH, HEIGHT),
        ("icon", generate_icon_svg(1024, 1024), 1024, 1024),
        ("banner", generate_banner_svg(680, 240), 680, 240),
    ]
    for name, svg, w, h in specs:
        svg_path = OUT_DIR / f"{name}.svg"
        png_path = OUT_DIR / f"{name}.png"
        svg_path.write_text(svg, encoding="utf-8")
        subprocess.run(
            [
                "inkscape",
                str(svg_path),
                "--export-type=png",
                f"--export-filename={png_path}",
                f"--export-width={w}",
                f"--export-height={h}",
            ],
            check=True,
        )
        print(f"Generated {png_path} ({w}x{h}, {png_path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
