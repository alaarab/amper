import json
import os


def shell():
    with open(os.environ["AMPER_ART_CONTEXT"], encoding="utf-8") as context:
        return json.load(context)["palette"]["shell"]
