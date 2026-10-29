"""Show what a plugin's parameters mean: the text it displays at several raw positions.

Usage: python -m mlbench.probe PATH [param ...]   (no params: every parameter)
Used to write the parameter maps in `limiters.py`.
"""

import sys

import pedalboard


def main():
    path, names = sys.argv[1], sys.argv[2:]
    plugin = pedalboard.load_plugin(path)
    print(plugin.name, "| latency", plugin.reported_latency_samples)
    for name, param in plugin.parameters.items():
        if names and name not in names:
            continue
        saved = param.raw_value
        shown = []
        for raw in (0.0, 0.25, 0.5, 0.75, 1.0):
            param.raw_value = raw
            shown.append(param.string_value)
        param.raw_value = saved
        print(f"  {name}: {' | '.join(shown)}   (now {param.string_value})")


if __name__ == "__main__":
    main()
