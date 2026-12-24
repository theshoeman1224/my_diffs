def fetch(url):
    log.debug("fetching")
    resp = get(url)
    check(resp)
    return resp.json()
