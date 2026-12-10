# Jito Programs
This repository is home to Jito's on-chain programs that enable MEV collection and MEV sharing with SOL stakers; additionally
we may host useful on-chain program reference implementations here.

## Version Management

### Release Process

1. **Run the release command**:
   ```bash
   ./release
   ```

This will:
- Bump the version number
- Rebuild the IDLs
- Create a git tag
- Push changes and tags

## Cluster Builds

The two tip programs select their cluster with opposite Cargo features:

- `jito-tip-payment` builds for mainnet by default. Pass `--features jito-tip-payment/testnet` for the testnet program ID and block builder allowlist.
- `jito-tip-distribution` builds for testnet by default. Pass `--features jito-tip-distribution/mainnet` for the mainnet program ID.
