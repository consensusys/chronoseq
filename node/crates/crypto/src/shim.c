/* Helper functions over libsecp256k1 for ChronoSeq's transaction signatures. */
#include "src/secp256k1.c"
#include "src/precomputed_ecmult.c"
#include "src/precomputed_ecmult_gen.c"
#include "include/secp256k1_recovery.h"

secp256k1_context *cs_ctx(void) {
	return secp256k1_context_create(SECP256K1_CONTEXT_NONE);
}

/* signs the 32-byte hash; out is r || s || recovery id (65 bytes) */
int cs_sign(const secp256k1_context *ctx, const unsigned char *hash, const unsigned char *key, unsigned char *out) {
	secp256k1_ecdsa_recoverable_signature sig;
	int recid;
	if (!secp256k1_ecdsa_sign_recoverable(ctx, &sig, hash, key, NULL, NULL)) return 0;
	secp256k1_ecdsa_recoverable_signature_serialize_compact(ctx, out, &recid, &sig);
	out[64] = (unsigned char)recid;
	return 1;
}

/* recovers the signer's public key (65 bytes, uncompressed) */
int cs_recover(const secp256k1_context *ctx, const unsigned char *hash, const unsigned char *in, unsigned char *pk) {
	secp256k1_ecdsa_recoverable_signature sig;
	secp256k1_pubkey pub;
	size_t len = 65;
	if (in[64] > 3) return 0;
	if (!secp256k1_ecdsa_recoverable_signature_parse_compact(ctx, &sig, in, in[64])) return 0;
	if (!secp256k1_ecdsa_recover(ctx, &pub, &sig, hash)) return 0;
	return secp256k1_ec_pubkey_serialize(ctx, pk, &len, &pub, SECP256K1_EC_UNCOMPRESSED);
}
