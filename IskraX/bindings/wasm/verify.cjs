const assert = require('node:assert/strict');
const sdk = require(process.argv[2]);
assert.equal(sdk.verify_foundation(), true);
console.log('WASM: known policy vectors and MLS round-trips passed');
