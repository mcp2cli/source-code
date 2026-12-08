#!/usr/bin/env python3
"""Headless "browser" for the conformance auth scenarios.

`mcp2cli auth login` hands the authorization URL to `auth.browser_open_command`.
The conformance authorization server approves every request immediately and
answers with a redirect to the client's callback, so a browser only has to
follow that one hop: fetch the authorization URL without following redirects,
then deliver the `Location` (http://127.0.0.1:<port>/callback?code=...) to the
listener mcp2cli is running.
"""

import sys
import urllib.error
import urllib.request


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def main() -> int:
    url = sys.argv[-1]
    opener = urllib.request.build_opener(NoRedirect)
    try:
        response = opener.open(url, timeout=15)
        location = response.headers.get("Location")
    except urllib.error.HTTPError as err:
        location = err.headers.get("Location")
    if not location:
        print(f"browser.py: no redirect from {url}", file=sys.stderr)
        return 1
    try:
        urllib.request.urlopen(location, timeout=15).read()
    except urllib.error.HTTPError:
        # The callback page may answer with an error status (e.g. when the
        # client rejects the response); delivering it is all that matters.
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
