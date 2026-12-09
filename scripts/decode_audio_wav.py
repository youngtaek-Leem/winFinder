#!/usr/bin/env python3
"""Recover files from winFinder's 48 kHz, 16-bit stereo S/PDIF PCM WAV."""

import argparse
from array import array
from dataclasses import dataclass
from functools import reduce
import math
import operator
import os
from pathlib import Path
import re
import struct
import sys
import wave

SAMPLE_RATE = 48_000
WINDOW = SAMPLE_RATE // 50
MARKER_FRAMES = 3 * SAMPLE_RATE
ALIGNMENT = 2 * WINDOW
START_TONES = (950, 1450, 2050)
END_TONES = (2300, 1650, 1100)  # Read backwards from the end of the capture.
FRAME_BYTES = 4
SYNC = struct.pack("<8h", 23111, -15724, 9437, -29571, -8119, 27217, -19363, 6149)
SYNC_FRAMES = len(SYNC) // FRAME_BYTES
BLOCK_DATA = 253 * FRAME_BYTES
PARITY_BYTES = 2 * FRAME_BYTES
HEADER_BYTES = 29
TAG_BYTES = 16
MAX_FILE_BYTES = 10 * 1024 * 1024
MAX_NAME_UNITS = 255
MIN_PAYLOAD = TAG_BYTES + 4
MAX_PAYLOAD = TAG_BYTES + 2 + 2 * MAX_NAME_UNITS + MAX_FILE_BYTES
MAX_KEY_FILE_BYTES = 512
PCM_DAMAGE = "The PCM recording exceeds the error correction limit."


class RestoreError(Exception):
    """A recording or key could not be restored."""


def read_key(path):
    with path.open("rb") as source:
        data = source.read(MAX_KEY_FILE_BYTES + 1)
    if len(data) > MAX_KEY_FILE_BYTES:
        raise RestoreError("The key file must contain 16 two-digit hexadecimal bytes.")
    if data.startswith(b"WFKEY"):
        if len(data) == 30 and data[5] == 2:
            return data[14:], data[6:14]
        raise RestoreError("Use the key from a winFinder S/PDIF PCM transfer.")
    data = data.removeprefix(b"\xef\xbb\xbf")
    if not re.fullmatch(rb"[ \t\r\n\x0b\x0c]*(?:[0-9a-fA-F]{2}[ \t\r\n\x0b\x0c]+){15}"
                        rb"[0-9a-fA-F]{2}[ \t\r\n\x0b\x0c]*", data):
        raise RestoreError("The key file must contain 16 two-digit hexadecimal bytes.")
    return bytes.fromhex(data.decode("ascii")), None


def read_pcm(recording, frames):
    data = recording.readframes(frames)
    if len(data) != frames * FRAME_BYTES:
        raise RestoreError("The WAV is truncated.")
    if sys.byteorder == "big":
        samples = array("h")
        samples.frombytes(data)
        samples.byteswap()
        return samples.tobytes()
    return data


def classify_tone(samples, coefficients):
    total = sum(samples)
    energy = sum(sample * sample for sample in samples) - total * total / WINDOW
    if energy < WINDOW * 16:
        return None
    for tone, coefficient in enumerate(coefficients):
        previous = before_previous = 0.0
        for sample in samples:
            previous, before_previous = (
                sample + coefficient * previous - before_previous, previous
            )
        power = previous**2 + before_previous**2 - coefficient * previous * before_previous
        if 2 * power >= 0.63 * WINDOW * energy:
            return tone
    return None


@dataclass
class MarkerTrack:
    tone: int = 0
    count: int = 0
    gap: int = 0
    edge: int = 0

    def update(self, tone, edge):
        if tone is None:
            self.gap += 1
            if self.gap > 2:
                self.tone = self.count = self.gap = 0
            return None
        if self.count and tone == self.tone:
            self.count += 1
        elif tone == self.tone + 1 and 45 <= self.count <= 55:
            self.tone = tone
            self.count = 1
        else:
            self.tone = 0
            self.count = int(tone == 0)
            self.edge = edge
        self.gap = 0
        return self.edge if self.tone == 2 and self.count == 45 else None


def find_marker(recording, end, limit):
    total = recording.getnframes()
    tones = END_TONES if end else START_TONES
    coefficients = [2 * math.cos(math.tau * tone / SAMPLE_RATE) for tone in tones]
    tracks = (MarkerTrack(), MarkerTrack())
    windows = max(0, (total - limit if end else limit) // WINDOW)
    for first in range(0, windows, 50):
        count = min(50, windows - first)
        offset = total - (first + count) * WINDOW if end else first * WINDOW
        recording.setpos(offset)
        data = read_pcm(recording, count * WINDOW)
        for index in range(count):
            block = count - index - 1 if end else index
            edge = offset + (block + int(end)) * WINDOW
            samples = struct.unpack_from(f"<{2 * WINDOW}h", data, block * WINDOW * FRAME_BYTES)
            for channel, track in enumerate(tracks):
                hit = track.update(classify_tone(samples[channel::2], coefficients), edge)
                if hit is not None:
                    return hit
    raise RestoreError(f"The {'end' if end else 'start'} marker was not found.")


def find_pcm_sync(recording, start, end):
    left = max(0, start - ALIGNMENT)
    right = min(start + ALIGNMENT + SYNC_FRAMES,
                end + ALIGNMENT + SYNC_FRAMES, recording.getnframes())
    recording.setpos(left)
    data = read_pcm(recording, max(0, right - left))
    for offset in range(0, len(data) - len(SYNC) + 1, FRAME_BYTES):
        mismatches = sum(
            data[offset + lane:offset + lane + FRAME_BYTES] != SYNC[lane:lane + FRAME_BYTES]
            for lane in range(0, len(SYNC), FRAME_BYTES)
        )
        if mismatches <= 1:
            return left + offset // FRAME_BYTES
    raise RestoreError("The PCM synchronization signal was not found. Check the stereo capture.")


# RS(255, 253), with roots 1 and 2 in GF(256) using the 0x11d polynomial.
GF_DOUBLE = tuple((value << 1) ^ (0x11D if value & 0x80 else 0) for value in range(256))
GF_LOG = [0] * 256
value = 1
for power in range(255):
    GF_LOG[value] = power
    value = GF_DOUBLE[value]


def correction_position(lane):
    # Evaluate the received polynomial at the two generator roots.
    first = reduce(operator.xor, lane, 0)
    second = 0
    for value in lane:
        second = GF_DOUBLE[second] ^ value
    if first == 0 and second == 0:
        return None
    if first == 0 or second == 0:
        raise RestoreError(PCM_DAMAGE)
    power = (GF_LOG[second] - GF_LOG[first]) % 255
    index = len(lane) - 1 - power
    if index < 0:
        raise RestoreError(PCM_DAMAGE)
    return index, first


def read_block(recording, size):
    data_frames = (size + FRAME_BYTES - 1) // FRAME_BYTES
    encoded = bytearray(read_pcm(recording, data_frames + PARITY_BYTES // FRAME_BYTES))
    for lane in range(FRAME_BYTES):
        correction = correction_position(encoded[lane::FRAME_BYTES])
        if correction is not None:
            position, magnitude = correction
            encoded[position * FRAME_BYTES + lane] ^= magnitude
    return encoded[:size]


def read_envelope(path):
    with wave.open(str(path), "rb") as recording:
        if (recording.getframerate(), recording.getsampwidth(), recording.getnchannels()) != (48000, 2, 2):
            raise RestoreError("Use a 48 kHz, 16-bit stereo PCM WAV.")
        lower = find_marker(recording, False, recording.getnframes()) + MARKER_FRAMES
        upper = find_marker(recording, True, lower) - MARKER_FRAMES
        sync = find_pcm_sync(recording, lower, upper)
        recording.setpos(sync + SYNC_FRAMES)
        size = int.from_bytes(read_block(recording, FRAME_BYTES), "little")
        if not HEADER_BYTES + MIN_PAYLOAD <= size <= HEADER_BYTES + MAX_PAYLOAD:
            raise RestoreError(PCM_DAMAGE)
        blocks = (size + BLOCK_DATA - 1) // BLOCK_DATA
        payload_frames = (size + FRAME_BYTES - 1) // FRAME_BYTES
        data_end = recording.tell() + payload_frames + blocks * (PARITY_BYTES // FRAME_BYTES)
        if data_end > recording.getnframes() or abs(data_end - upper) > ALIGNMENT:
            raise RestoreError(PCM_DAMAGE)
        data = bytearray()
        for offset in range(0, size, BLOCK_DATA):
            data.extend(read_block(recording, min(BLOCK_DATA, size - offset)))
    return bytes(data)


def open_envelope(data, key, expected_id, aesgcm, invalid_tag):
    header, ciphertext = data[:HEADER_BYTES], data[HEADER_BYTES:]
    if header[:5] != b"WFAV\x01" or len(ciphertext) != int.from_bytes(header[25:29], "little"):
        raise RestoreError("The winFinder envelope is invalid.")
    if expected_id is not None and header[5:13] != expected_id:
        raise RestoreError("The key file belongs to a different transfer.")
    try:
        payload = aesgcm(key).decrypt(header[13:25], ciphertext, header)
    except invalid_tag:
        raise RestoreError("Authentication failed. Check the key and recording.") from None
    units = int.from_bytes(payload[:2], "little")
    offset = 2 + 2 * units
    if not 1 <= units <= MAX_NAME_UNITS or offset > len(payload) or len(payload) - offset > MAX_FILE_BYTES:
        raise RestoreError("The stored file name or size is invalid.")
    name = payload[2:offset].decode("utf-16-le")
    stem = name.split(".", 1)[0].rstrip().upper()
    if (name.endswith((" ", ".")) or any(ch < " " or ch in '"<>|:*?/\\' for ch in name)
            or stem in {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"}
            or re.fullmatch(r"(?:COM|LPT)[1-9¹²³]", stem)):
        raise RestoreError("The stored file name is invalid.")
    return name, payload[offset:]


def save_file(folder, name, data):
    folder.mkdir(parents=True, exist_ok=True)
    original = Path(name)
    for index in range(10_000):
        file = folder / (name if index == 0 else f"{original.stem} ({index}){original.suffix}")
        try:
            output = open(file, "xb", opener=lambda path, flags: os.open(path, flags, 0o600))
        except FileExistsError:
            continue
        try:
            with output:
                output.write(data)
        except BaseException:
            file.unlink(missing_ok=True)
            raise
        return file
    raise RestoreError("Could not find an unused output file name.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wav", type=Path, help="winFinder WAV or a bit-exact S/PDIF capture")
    parser.add_argument("key", type=Path, help="text key file written by winFinder")
    parser.add_argument("-o", "--output-dir", type=Path, default=Path("."), help="restore directory")
    args = parser.parse_args()
    try:
        from cryptography.exceptions import InvalidTag
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    except ImportError:
        parser.exit(1, "Install the cryptography package with python3 -m pip install cryptography.\n")
    try:
        key, expected_id = read_key(args.key)
        name, data = open_envelope(read_envelope(args.wav), key, expected_id, AESGCM, InvalidTag)
        result = save_file(args.output_dir, name, data)
    except (RestoreError, wave.Error, OSError, EOFError, UnicodeError) as error:
        parser.exit(1, f"winFinder restore failed: {error}\n")
    print(result)
    return 0


if __name__ == "__main__":
    sys.exit(main())
