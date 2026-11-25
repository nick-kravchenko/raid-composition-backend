#!/usr/bin/env python3
"""Read-only public contract probe; never prints credentials or upstream payloads."""
import base64
import json
from pathlib import Path
import urllib.error
import urllib.request


def main():
    values = {}
    for raw in (Path(__file__).resolve().parents[1] / '.env').read_text().splitlines():
        line = raw.strip()
        if line and not line.startswith('#') and '=' in line:
            key, value = line.removeprefix('export ').split('=', 1)
            values[key.strip()] = value.strip().strip('\"\'')
    credentials = values.get('BNET_CLIENT_ID', '') + ':' + values.get('BNET_CLIENT_SECRET', '')
    request = urllib.request.Request('https://oauth.battle.net/token', data=b'grant_type=client_credentials', headers={
        'Authorization': 'Basic ' + base64.b64encode(credentials.encode()).decode(),
        'Content-Type': 'application/x-www-form-urlencoded',
    })
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            token = json.load(response)['access_token']
        print('Application token obtained (redacted).')
        for game, resource in [('classicann', 'realm'), ('forever', 'ruleset')]:
            url = f'https://eu.api.blizzard.com/data/wow/{resource}/index?namespace=dynamic-{game}-eu&locale=en_GB'
            req = urllib.request.Request(url, headers={'Authorization': 'Bearer ' + token})
            with urllib.request.urlopen(req, timeout=20) as response:
                payload = json.load(response)
                print(game, 'HTTP', response.status, 'keys:', ','.join(sorted(payload)))
    except urllib.error.HTTPError as error:
        print('Probe failed: HTTP', error.code, '(response body redacted).')
        return 1
    except (OSError, ValueError, KeyError):
        print('Probe failed: network unavailable, missing configuration, or invalid response (details redacted).')
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
