#!/usr/bin/env python3
"""Opt-in DNS-SD announcement on the relay's Linux host."""

import argparse
import configparser
import ipaddress
import json
from pathlib import Path
import re
import signal
import subprocess
import sys


AVAHI = "org.freedesktop.Avahi"
SERVICE_TYPE = "_mst-relay._tcp"
IPV4_PROTOCOL = 0
NO_REVERSE = 16
ENTRY_COLLISION = 3
ENTRY_FAILURE = 4
SERVER_RUNNING = 2
LOCAL_NETWORKS = tuple(
    ipaddress.IPv4Network(value)
    for value in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16")
)


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interface", required=True, help="An explicit Linux LAN interface")
    parser.add_argument("--address", required=True, type=ipaddress.IPv4Address)
    parser.add_argument("--name", required=True, help="Neutral relay name, one ASCII DNS label")
    parser.add_argument("--port", required=True, type=int, help="Actual relay SSH control port")
    parser.add_argument("--avahi-config", type=Path, default=Path("/etc/avahi/avahi-daemon.conf"))
    options = parser.parse_args(argv)
    if re.fullmatch(r"[A-Za-z0-9_.-]{1,15}", options.interface) is None:
        parser.error("invalid interface name")
    if re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,47}[A-Za-z0-9])?", options.name) is None:
        parser.error("use a neutral DNS label (up to 49 characters)")
    if not any(options.address in network for network in LOCAL_NETWORKS):
        parser.error("the announcement requires an IPv4 private or link-local address")
    if not 1 <= options.port <= 65535:
        parser.error("invalid relay control port")
    return options


def validate_network(options):
    config = configparser.ConfigParser(interpolation=None)
    with options.avahi_config.open(encoding="utf-8") as stream:
        config.read_file(stream)
    if config.getboolean("reflector", "enable-reflector", fallback=False):
        raise ValueError("Avahi reflection must be disabled")
    # iproute2 provides JSON. Only the explicitly selected local interface is read.
    data = subprocess.run(
        ["env", "LC_ALL=C", "ip", "-j", "-4", "address", "show", "dev", options.interface],
        check=True,
        capture_output=True,
        text=True,
        timeout=3,
    )
    interfaces = json.loads(data.stdout)
    if len(interfaces) != 1:
        raise ValueError("cannot identify the selected interface")
    interface = interfaces[0]
    if (
        interface["ifname"] != options.interface
        or interface["ifindex"] <= 0
        or not {"UP", "LOWER_UP", "MULTICAST"} <= set(interface["flags"])
        or not any(
            item["family"] == "inet" and item["local"] == str(options.address)
            for item in interface["addr_info"]
        )
    ):
        raise ValueError("the selected interface cannot publish this address")
    return interface["ifindex"]


def announce(options):
    import dbus
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib

    index = validate_network(options)
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    server = dbus.Interface(bus.get_object(AVAHI, "/"), f"{AVAHI}.Server")
    if server.GetState() != SERVER_RUNNING or server.GetNetworkInterfaceIndexByName(options.interface) != index:
        raise ValueError("Avahi cannot confirm the selected interface")
    group = dbus.Interface(bus.get_object(AVAHI, server.EntryGroupNew()), f"{AVAHI}.EntryGroup")
    hostname = f"{options.name.lower()}-mst.local"
    loop = GLib.MainLoop()
    failed = False

    def stop():
        loop.quit()
        return False

    def check_network():
        nonlocal failed
        try:
            if validate_network(options) == index and server.GetState() == SERVER_RUNNING:
                return True
        except (OSError, ValueError, KeyError, subprocess.SubprocessError, configparser.Error, dbus.DBusException):
            pass
        failed = True
        return stop()

    def state_changed(state, _error):
        nonlocal failed
        if state in (ENTRY_COLLISION, ENTRY_FAILURE):
            failed = True
            stop()

    state_subscription = group.connect_to_signal("StateChanged", state_changed)
    try:
        group.AddAddress(index, IPV4_PROTOCOL, NO_REVERSE, hostname, str(options.address))
        group.AddService(
            index, IPV4_PROTOCOL, 0, options.name, SERVICE_TYPE, "local", hostname,
            dbus.UInt16(options.port), dbus.Array([dbus.ByteArray(b"v=1")], signature="ay"),
        )
        group.Commit()
        GLib.timeout_add_seconds(3, check_network)
        for signum in (signal.SIGTERM, signal.SIGINT):
            GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signum, stop)
        loop.run()
    finally:
        state_subscription.remove()
        group.Free()
    return 1 if failed else 0


if __name__ == "__main__":
    try:
        sys.exit(announce(arguments()))
    except Exception as exc:
        # Arguments, addresses and D-Bus diagnostic payloads stay out of logs.
        print(f"Relay announcement stopped ({type(exc).__name__}).", file=sys.stderr)
        sys.exit(1)
