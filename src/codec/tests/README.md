# Format 2 vectors

These fixed files are independent of the Rust writer. Node 26.15.1 generated
them offline with crypto.argon2Sync (OpenSSL 3.5.10), crypto.createHash
for SHA-256 and libsodium-wrappers 0.9.0 for XChaCha20-Poly1305-IETF.
No generator runs during tests.

Use the version 1 catalog in tests.rs. The password is the UTF-8 string
`codec-fixture-only`. Argon2id v19 uses 65,536 KiB, three passes, four
lanes and a 32-byte result. The ordered schema fingerprint input is

```json
[1,[["authors","id",{"id":"text","name":"text"},{},[]],["books","id",{"authorId":"text","id":"text","title":"text"},{"authorId":"authors"},["authorId"]]],[[],[],[]],null]
```

Each fill repeats one hex byte. Continue the same sequence into the child.

| Fill | Bytes | Use |
| --- | ---: | --- |
| 01 | 16 | Vault ID |
| 02 | 16 | Slot ID |
| 03 | 16 | Salt |
| 04 | 32 | Data key |
| 05 | 24 | Key wrap nonce |
| 06 | 24 | Author a1 nonce |
| 07 | 24 | Book b1 nonce |
| 08 | 24 | Book b2 nonce |
| 09 | 24 | Genesis manifest nonce |
| 0a | 24 | Changed book b1 nonce |
| 0b | 24 | Child manifest nonce |

Genesis has no parents. The child uses 32 bytes of 07 as independent
parent evidence. Both use authors.jsonl for authors. The matching
genesis.jsonl or child.jsonl holds books. The compact UTF-8 inputs
below exclude the line feed. Only the child replaces Draft with Tides.

```jsonl
{"id":"a1","name":"Ada"}
{"authorId":"a1","id":"b1","title":"Draft"}
{"authorId":"a1","id":"b2","title":"Waves"}
```

Use compact JSON.stringify without LF for the binding and associated data.
Wrap the data key under the derived key with ["wrap",2,V,1,K,1,salt].
Seal each row with ["row",2,V,1,1,C,id,1,K] under the data key. C is
the collection name. Each manifest entry is [name,SHA-256].
Hex strings are lowercase. Encode combined
ciphertext and tag as unpadded base64url. Hash each complete JSONL file
including LF after every envelope. Authenticate empty plaintext under the
data key with ["manifest",manifestWithoutTag], append the base64url tag
as the final field, then terminate the manifest with LF.
