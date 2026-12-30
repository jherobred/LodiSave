"""Offline tests for story ownership and exact card selection."""
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'android/app/src/main/python'))
import lodi

url = "https://www.facebook.com/stories/10/42"
def bucket(person, username):
    return {"story_bucket_owner": {"id":person, "username":username},
            "unified_stories": [{"story_card_info":{}, "id":"42", "attachment":{
                "__typename":"Photo", "image":{"uri":"https://example.test/"+person}}}]}
def check(data, card="42"):
    page = '<script type="application/json">'+json.dumps(data)+'</script>'
    lodi.LOCAL.cookies = True
    lodi.page_of = lambda *args, **kwargs: (page,url)
    return lodi.fb_story_items(url, card)

data = [bucket("10", "test.user"), bucket("20", "wrong")]
items = check(data)
assert len(items) == 1 and items[0]["src"].endswith("/10")
assert lodi.label(items[0]["who"],url,items[0]["name"]).startswith("@test.user")
assert not check(data, "41")
for invalid in ([bucket("10","")], [bucket("20","wrong")], [bucket("10","one"),bucket("10","two")]):
    try:
        check(invalid)
    except lodi.Failure:
        continue
    raise AssertionError("Unverified owner accepted")
print("Story checks passed")
