"""Write the facts StashDDL follows from gallery-dl's extractors as JSON.

Reads each module listed in config.json and records, per extractor class
defined in it: category, root, URL pattern, pacing, User-Agent choice and
other request settings, and the instances (sites) a shared extractor
serves. Only these facts are kept, never code: gallery-dl is GPL-2.0.

    python snapshot.py <dir holding the gallery_dl package> <config.json> <out.json>
"""
import importlib
import inspect
import json
import sys

FIELDS = [
    "category", "subcategory", "basecategory", "root", "pattern",
    "request_interval", "request_interval_min", "request_interval_429",
    "download_interval", "useragent", "browser", "referer", "tls12",
    "cookies_domain",
]


VERSION = ""


def plain(v):
    if isinstance(v, str):
        # The version inside User-Agents changes with every release.
        return v.replace(VERSION, "{version}") if VERSION else v
    if isinstance(v, (int, float, bool)) or v is None:
        return v
    if isinstance(v, (list, tuple)):
        return [plain(x) for x in v]
    if isinstance(v, dict):
        return {str(k): plain(x) for k, x in sorted(v.items(), key=lambda i: str(i[0]))}
    if hasattr(v, "pattern"):  # a compiled regex
        return v.pattern
    return repr(v)


def main(gdl_dir, config_path, out_path):
    sys.path.insert(0, gdl_dir)
    from gallery_dl import util, version
    from gallery_dl.extractor.common import Extractor

    global VERSION
    VERSION = version.__version__
    agents = {
        getattr(util, n): n for n in dir(util) if n.startswith("USERAGENT")
    }
    with open(config_path, encoding="utf-8") as f:
        config = json.load(f)

    modules = {}
    for name in config["modules"]:
        try:
            mod = importlib.import_module("gallery_dl.extractor." + name)
        except ImportError as e:
            modules[name] = {"missing": str(e)}
            continue
        classes = {}
        for cname, cls in inspect.getmembers(mod, inspect.isclass):
            if cls.__module__ != mod.__name__ or not issubclass(cls, Extractor):
                continue
            # A subclass lists only what differs from its parent in this
            # module; the module's base class lists everything.
            parent = cls.__mro__[1]
            if parent.__module__ != mod.__name__:
                parent = None
            facts = {}
            for k in FIELDS:
                v = getattr(cls, k, None)
                if parent is not None and getattr(parent, k, None) == v:
                    continue
                if k == "useragent" and v in agents:
                    v = agents[v]  # by name: the strings carry the version
                facts[k] = plain(v)
            instances = getattr(cls, "instances", None)
            if instances and cname == cls.__mro__[0].__name__ and "instances" in cls.__dict__:
                facts["instances"] = plain([list(i) for i in instances])
            classes[cname] = facts
        modules[name] = classes

    out = {
        "version": version.__version__,
        "userAgents": {n: plain(v) for v, n in sorted(agents.items(), key=lambda i: i[1])},
        "modules": modules,
    }
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(out, f, indent=1, sort_keys=True, ensure_ascii=False)
        f.write("\n")


if __name__ == "__main__":
    main(*sys.argv[1:4])
