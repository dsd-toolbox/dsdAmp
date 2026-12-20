#!/usr/bin/env python3
"""Minimal X11 XDND drag-and-drop sender for end-to-end testing of dsdamp under Xvfb.

Finds the dsdamp window by title and XdndAware property, claims XdndSelection,
sends XdndEnter + XdndPosition + XdndDrop with a text/uri-list payload for the
file paths passed on the command line, answers SelectionRequest, and verifies
XdndStatus and XdndFinished both report acceptance.
"""

from __future__ import annotations

import ctypes
import ctypes.util
import pathlib
import select
import sys
import time

ANY_PROPERTY_TYPE = 0
CURRENT_TIME = 0
PROP_MODE_REPLACE = 0
CLIENT_MESSAGE = 33
SELECTION_REQUEST = 30
SELECTION_NOTIFY = 31

c_ulong = ctypes.c_ulong
c_long = ctypes.c_long
c_int = ctypes.c_int
c_uint = ctypes.c_uint
c_void_p = ctypes.c_void_p
c_char_p = ctypes.c_char_p
c_ubyte = ctypes.c_ubyte


class ClientMessageData(ctypes.Union):
    _fields_ = [
        ("b", ctypes.c_char * 20),
        ("s", ctypes.c_short * 10),
        ("l", c_long * 5),
    ]


class XClientMessageEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("window", c_ulong),
        ("message_type", c_ulong),
        ("format", c_int),
        ("data", ClientMessageData),
    ]


class XSelectionRequestEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("owner", c_ulong),
        ("requestor", c_ulong),
        ("selection", c_ulong),
        ("target", c_ulong),
        ("property", c_ulong),
        ("time", c_ulong),
    ]


class XSelectionEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("requestor", c_ulong),
        ("selection", c_ulong),
        ("target", c_ulong),
        ("property", c_ulong),
        ("time", c_ulong),
    ]


class XEvent(ctypes.Union):
    _fields_ = [
        ("type", c_int),
        ("xclient", XClientMessageEvent),
        ("xselectionrequest", XSelectionRequestEvent),
        ("xselection", XSelectionEvent),
        ("pad", c_long * 24),
    ]


def load_x11() -> ctypes.CDLL:
    libname = ctypes.util.find_library("X11") or "libX11.so.6"
    x11 = ctypes.CDLL(libname)

    x11.XOpenDisplay.argtypes = [c_char_p]
    x11.XOpenDisplay.restype = c_void_p
    x11.XCloseDisplay.argtypes = [c_void_p]
    x11.XCloseDisplay.restype = c_int
    x11.XDefaultRootWindow.argtypes = [c_void_p]
    x11.XDefaultRootWindow.restype = c_ulong
    x11.XInternAtom.argtypes = [c_void_p, c_char_p, c_int]
    x11.XInternAtom.restype = c_ulong
    x11.XQueryTree.argtypes = [
        c_void_p,
        c_ulong,
        ctypes.POINTER(c_ulong),
        ctypes.POINTER(c_ulong),
        ctypes.POINTER(ctypes.POINTER(c_ulong)),
        ctypes.POINTER(c_uint),
    ]
    x11.XQueryTree.restype = c_int
    x11.XGetWindowProperty.argtypes = [
        c_void_p,
        c_ulong,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        ctypes.POINTER(c_ulong),
        ctypes.POINTER(c_int),
        ctypes.POINTER(c_ulong),
        ctypes.POINTER(c_ulong),
        ctypes.POINTER(ctypes.POINTER(c_ubyte)),
    ]
    x11.XGetWindowProperty.restype = c_int
    x11.XFree.argtypes = [c_void_p]
    x11.XFree.restype = c_int
    x11.XCreateSimpleWindow.argtypes = [
        c_void_p,
        c_ulong,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_uint,
        c_ulong,
        c_ulong,
    ]
    x11.XCreateSimpleWindow.restype = c_ulong
    x11.XSetSelectionOwner.argtypes = [c_void_p, c_ulong, c_ulong, c_ulong]
    x11.XSetSelectionOwner.restype = c_int
    x11.XGetSelectionOwner.argtypes = [c_void_p, c_ulong]
    x11.XGetSelectionOwner.restype = c_ulong
    x11.XChangeProperty.argtypes = [
        c_void_p,
        c_ulong,
        c_ulong,
        c_ulong,
        c_int,
        c_int,
        c_char_p,
        c_int,
    ]
    x11.XChangeProperty.restype = c_int
    x11.XSendEvent.argtypes = [c_void_p, c_ulong, c_int, c_long, ctypes.POINTER(XEvent)]
    x11.XSendEvent.restype = c_int
    x11.XFlush.argtypes = [c_void_p]
    x11.XFlush.restype = c_int
    x11.XConnectionNumber.argtypes = [c_void_p]
    x11.XConnectionNumber.restype = c_int
    x11.XPending.argtypes = [c_void_p]
    x11.XPending.restype = c_int
    x11.XNextEvent.argtypes = [c_void_p, ctypes.POINTER(XEvent)]
    x11.XNextEvent.restype = c_int
    x11.XTranslateCoordinates.argtypes = [
        c_void_p,
        c_ulong,
        c_ulong,
        c_int,
        c_int,
        ctypes.POINTER(c_int),
        ctypes.POINTER(c_int),
        ctypes.POINTER(c_ulong),
    ]
    x11.XTranslateCoordinates.restype = c_int
    return x11


def get_property(x11: ctypes.CDLL, dpy: c_void_p, win: int, prop: int) -> tuple[int, int, bytes]:
    actual_type = c_ulong()
    actual_format = c_int()
    nitems = c_ulong()
    bytes_after = c_ulong()
    data = ctypes.POINTER(c_ubyte)()
    rc = x11.XGetWindowProperty(
        dpy,
        win,
        prop,
        0,
        1024,
        0,
        ANY_PROPERTY_TYPE,
        ctypes.byref(actual_type),
        ctypes.byref(actual_format),
        ctypes.byref(nitems),
        ctypes.byref(bytes_after),
        ctypes.byref(data),
    )
    if rc != 0 or not data:
        return (0, 0, b"")
    try:
        if actual_format.value == 8:
            raw = ctypes.string_at(data, nitems.value)
        elif actual_format.value == 16:
            raw = ctypes.string_at(data, nitems.value * 2)
        elif actual_format.value == 32:
            raw = ctypes.string_at(data, nitems.value * ctypes.sizeof(c_long))
        else:
            raw = b""
        return (actual_type.value, actual_format.value, raw)
    finally:
        x11.XFree(data)


def find_target(
    x11: ctypes.CDLL,
    dpy: c_void_p,
    root: int,
    atoms: dict[str, int],
    title: str,
) -> tuple[int, int] | None:
    stack = [root]
    while stack:
        win = stack.pop()
        _, fmt, raw = get_property(x11, dpy, win, atoms["XdndAware"])
        if fmt == 32 and len(raw) >= ctypes.sizeof(c_long):
            version = c_long.from_buffer_copy(raw[: ctypes.sizeof(c_long)]).value
            if version >= 3:
                for prop_name in ("_NET_WM_NAME", "WM_NAME"):
                    _, nfmt, nraw = get_property(x11, dpy, win, atoms[prop_name])
                    if nfmt == 8 and nraw.decode("utf-8", errors="ignore").rstrip("\0") == title:
                        return (win, min(int(version), 5))
        qroot = c_ulong()
        parent = c_ulong()
        children = ctypes.POINTER(c_ulong)()
        nchildren = c_uint()
        if x11.XQueryTree(
            dpy,
            win,
            ctypes.byref(qroot),
            ctypes.byref(parent),
            ctypes.byref(children),
            ctypes.byref(nchildren),
        ):
            for i in range(nchildren.value):
                stack.append(children[i])
            if children:
                x11.XFree(children)
    return None


def send_client_message(
    x11: ctypes.CDLL,
    dpy: c_void_p,
    target: int,
    msg_type: int,
    data: list[int],
) -> None:
    ev = XEvent()
    ev.xclient.type = CLIENT_MESSAGE
    ev.xclient.window = target
    ev.xclient.message_type = msg_type
    ev.xclient.format = 32
    for i, value in enumerate(data):
        ev.xclient.data.l[i] = value
    if not x11.XSendEvent(dpy, target, 0, 0, ctypes.byref(ev)):
        raise RuntimeError(f"XSendEvent failed for target {target:#x}")
    x11.XFlush(dpy)


def main() -> int:
    if len(sys.argv) < 2:
        print("usage: x11_xdnd_drop.py FILE [FILE ...]", file=sys.stderr)
        return 2

    files = [pathlib.Path(p).resolve() for p in sys.argv[1:]]
    payload = ("\r\n".join(p.as_uri() for p in files) + "\r\n").encode("utf-8")

    x11 = load_x11()
    dpy = x11.XOpenDisplay(None)
    if not dpy:
        print("x11_xdnd_drop: failed to open DISPLAY", file=sys.stderr)
        return 1

    try:
        root = x11.XDefaultRootWindow(dpy)
        atom_names = [
            "WM_NAME",
            "_NET_WM_NAME",
            "XdndAware",
            "XdndEnter",
            "XdndPosition",
            "XdndStatus",
            "XdndDrop",
            "XdndFinished",
            "XdndSelection",
            "XdndActionCopy",
            "text/uri-list",
        ]
        atoms = {name: x11.XInternAtom(dpy, name.encode("ascii"), 0) for name in atom_names}

        deadline = time.monotonic() + 10.0
        found = None
        while time.monotonic() < deadline:
            found = find_target(x11, dpy, root, atoms, "dsdamp")
            if found is not None:
                break
            time.sleep(0.05)
        if found is None:
            print("x11_xdnd_drop: timed out waiting for XdndAware dsdamp window", file=sys.stderr)
            return 1
        target, version = found

        src = x11.XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0)
        x11.XSetSelectionOwner(dpy, atoms["XdndSelection"], src, CURRENT_TIME)
        x11.XFlush(dpy)
        if x11.XGetSelectionOwner(dpy, atoms["XdndSelection"]) != src:
            print("x11_xdnd_drop: failed to claim XdndSelection", file=sys.stderr)
            return 1

        rx = c_int()
        ry = c_int()
        child = c_ulong()
        x11.XTranslateCoordinates(dpy, target, root, 20, 20, ctypes.byref(rx), ctypes.byref(ry), ctypes.byref(child))
        pos = ((rx.value & 0xFFFF) << 16) | (ry.value & 0xFFFF)

        send_client_message(
            x11,
            dpy,
            target,
            atoms["XdndEnter"],
            [src, version << 24, atoms["text/uri-list"], 0, 0],
        )
        send_client_message(
            x11,
            dpy,
            target,
            atoms["XdndPosition"],
            [src, 0, pos, CURRENT_TIME, atoms["XdndActionCopy"]],
        )

        fd = x11.XConnectionNumber(dpy)
        got_status = False
        sent_drop = False
        answered_selection = False
        while time.monotonic() < deadline:
            while x11.XPending(dpy) == 0:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                select.select([fd], [], [], min(remaining, 0.1))
            if x11.XPending(dpy) == 0:
                continue

            ev = XEvent()
            x11.XNextEvent(dpy, ctypes.byref(ev))
            if ev.type == SELECTION_REQUEST:
                req = ev.xselectionrequest
                reply = XEvent()
                reply.xselection.type = SELECTION_NOTIFY
                reply.xselection.requestor = req.requestor
                reply.xselection.selection = req.selection
                reply.xselection.target = req.target
                reply.xselection.time = req.time
                if req.selection == atoms["XdndSelection"] and req.target == atoms["text/uri-list"]:
                    prop = req.property or req.target
                    x11.XChangeProperty(
                        dpy,
                        req.requestor,
                        prop,
                        atoms["text/uri-list"],
                        8,
                        PROP_MODE_REPLACE,
                        payload,
                        len(payload),
                    )
                    reply.xselection.property = prop
                    answered_selection = True
                else:
                    reply.xselection.property = 0
                x11.XSendEvent(dpy, req.requestor, 0, 0, ctypes.byref(reply))
                x11.XFlush(dpy)
            elif ev.type == CLIENT_MESSAGE:
                msg = ev.xclient
                if msg.message_type == atoms["XdndStatus"]:
                    if (msg.data.l[1] & 1) == 0:
                        print("x11_xdnd_drop: target rejected XdndPosition", file=sys.stderr)
                        return 1
                    got_status = True
                elif msg.message_type == atoms["XdndFinished"]:
                    if (msg.data.l[1] & 1) == 0:
                        print("x11_xdnd_drop: target rejected XdndDrop", file=sys.stderr)
                        return 1
                    if not answered_selection:
                        print("x11_xdnd_drop: XdndFinished arrived without selection read", file=sys.stderr)
                        return 1
                    return 0

            # winit sends XdndStatus before processing SelectionNotify; wait for both
            # so SelectionNotify is flushed on this connection strictly before XdndDrop.
            if got_status and answered_selection and not sent_drop:
                send_client_message(
                    x11,
                    dpy,
                    target,
                    atoms["XdndDrop"],
                    [src, 0, CURRENT_TIME, 0, 0],
                )
                sent_drop = True

        print(
            f"x11_xdnd_drop: timed out (answered_selection={answered_selection}, sent_drop={sent_drop})",
            file=sys.stderr,
        )
        return 1
    finally:
        x11.XCloseDisplay(dpy)


if __name__ == "__main__":
    raise SystemExit(main())
