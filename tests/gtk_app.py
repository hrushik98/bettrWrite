"""An app with two text fields for the X11 tests: gtk_app.py TITLE TEXT [STALL]

TITLE is also its WM_CLASS. It sleeps STALL seconds before it handles Ctrl+V, and Escape closes it.
"""

import sys
import time

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk

title, text, stall = (sys.argv[1:] + ["0"])[:3]


def on_key(_, event):
    if event.keyval == Gdk.KEY_Escape:
        Gtk.main_quit()
    if event.keyval == Gdk.KEY_v and event.state & Gdk.ModifierType.CONTROL_MASK:
        time.sleep(float(stall))
    return False


window = Gtk.Window(title=title)
window.set_default_size(400, 400)
window.set_wmclass(title, title)
window.connect("key-press-event", on_key)
window.connect("destroy", Gtk.main_quit)
box = Gtk.VBox(homogeneous=True)
window.add(box)
for content in (text, "second field"):
    view = Gtk.TextView()
    view.get_buffer().set_text(content)
    box.add(view)
window.show_all()
Gtk.main()
