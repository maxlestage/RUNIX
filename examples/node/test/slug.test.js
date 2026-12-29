import assert from "node:assert/strict";
import { test } from "node:test";

import { slug } from "../slug.js";

test("accents and signs go", () => {
  assert.equal(slug("Déjà vu!"), "deja-vu");
});

test("words are kept apart", () => {
  assert.equal(slug("  Build. Test. Ship. "), "build-test-ship");
});
