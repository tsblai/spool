"""One audio-only GStreamer pipeline per Spool preview worker."""
import json
import sys
from pathlib import Path

import gi

gi.require_version("Gst", "1.0")
from gi.repository import Gst

Gst.init(None)
player = Gst.ElementFactory.make("playbin")
player.props.flags = 2  # GstPlayFlags.AUDIO, disable video and subtitles
sink = Gst.ElementFactory.make(sys.argv[1])
if not sink:
    raise RuntimeError("Missing GStreamer audio sink")
if sys.argv[1] == "fakesink":
    sink.props.sync = True
player.props.audio_sink = sink
bus = player.get_bus()
source = None


def check_bus():
    message = bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
    if message and message.type == Gst.MessageType.ERROR:
        raise RuntimeError(message.parse_error()[0].message)
    return message is None


def transition(state):
    result = player.set_state(state)
    if result == Gst.StateChangeReturn.ASYNC:
        result = player.get_state(2 * Gst.SECOND)[0]
    if result != Gst.StateChangeReturn.SUCCESS:
        check_bus()
        raise RuntimeError("GStreamer could not enter " + state.value_nick)


def handle(command):
    global source
    action = command[0]
    if action == "play":
        _, path, start, end = command
        if source != path:
            player.set_state(Gst.State.NULL)
            player.props.uri = Path(path).absolute().as_uri()
            source = path
        transition(Gst.State.PAUSED)
        if not player.seek(1.0, Gst.Format.TIME,
                           Gst.SeekFlags.FLUSH | Gst.SeekFlags.ACCURATE,
                           Gst.SeekType.SET, round(start * Gst.SECOND),
                           Gst.SeekType.SET, round(end * Gst.SECOND)):
            raise RuntimeError("GStreamer could not seek in this recording")
        transition(Gst.State.PLAYING)
        return start
    if action == "stop":
        player.set_state(Gst.State.NULL)
        source = None
        return None
    if action == "pause":
        transition(Gst.State.PAUSED)
    if check_bus():
        ok, time = player.query_position(Gst.Format.TIME)
        if ok and time >= 0:
            return time / Gst.SECOND
    return None


try:
    for line in sys.stdin:
        try:
            reply = handle(json.loads(line))
        except Exception as error:
            player.set_state(Gst.State.NULL)
            source = None
            reply = str(error)
        print(json.dumps(reply), flush=True)
finally:
    player.set_state(Gst.State.NULL)
