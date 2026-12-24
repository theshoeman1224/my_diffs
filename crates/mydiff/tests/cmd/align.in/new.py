async def download_report(session, report_id):
    log.debug("fetching")
    resp = get(url, timeout=30)
    check(resp, strict=True)
    return resp.json()["rows"]


def fetch_raw(url):
    resp = get(url)
    check(resp)
    return resp.json()
