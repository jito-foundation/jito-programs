use anchor_lang::{AccountDeserialize, InstructionData, ToAccountMetas};
use jito_tip_distribution::state::{Config, ValidatorPayoutConfig};
use solana_program_test::{ProgramTest, ProgramTestContext};
use solana_sdk::{
    account::Account,
    clock::Clock,
    instruction::Instruction,
    pubkey,
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    signer::keypair::keypair_from_seed,
    transaction::{Transaction, TransactionError},
};
use solana_sdk_ids::{system_program, vote};

/// CI runs this against the `mainnet` build (`cargo build-sbf --features mainnet`).
const PROGRAM_ID: Pubkey = pubkey!("4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7");

/// node = new identity (seed 2), authorized voters {700: old (seed 1), 702: new}.
const VOTE_ACCOUNT: &[u8] =
    include_bytes!("../../vote-state/tests/fixtures/vote-account-rotation.bin");

const EPOCH: u64 = 703;
const COMMISSION_BPS: u16 = 1000;

async fn send(
    ctx: &mut ProgramTestContext,
    ix: Instruction,
    signer: &Keypair,
) -> Result<(), TransactionError> {
    let blockhash = ctx.get_new_latest_blockhash().await.unwrap();
    let tx =
        Transaction::new_signed_with_payer(&[ix], Some(&signer.pubkey()), &[signer], blockhash);
    ctx.banks_client.process_transaction(tx).await.map_err(|e| {
        use solana_program_test::BanksClientError;
        match e {
            BanksClientError::TransactionError(e) => e,
            BanksClientError::SimulationError { err, .. } => err,
            other => panic!("unexpected banks error: {other:?}"),
        }
    })
}

fn config_pda() -> (Pubkey, u8) {
    Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID)
}

fn payout_config_pda(vote: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[ValidatorPayoutConfig::SEED, vote.as_ref()], &PROGRAM_ID)
}

fn init_with_withdrawer_ix(
    vote: &Pubkey,
    withdrawer: &Pubkey,
    merkle_root_upload_authority: Pubkey,
    validator_commission_bps: u16,
) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::InitializeValidatorPayoutConfigWithWithdrawer {
            config: config_pda().0,
            validator_payout_config: payout_config_pda(vote).0,
            validator_vote_account: *vote,
            authorized_withdrawer: *withdrawer,
            system_program: system_program::id(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::InitializeValidatorPayoutConfigWithWithdrawer {
            merkle_root_upload_authority,
            validator_commission_bps,
        }
        .data(),
    }
}

/// A validator that has never created a [TipDistributionAccount]: a vote account, no TDA, and
/// no payout config.
///
/// The fixture's `authorized_withdrawer` is patched to the seed-3 keypair so the test can sign
/// as it; it sits directly after `node_pubkey`.
async fn setup() -> (ProgramTestContext, Pubkey, Keypair, Keypair) {
    let node = keypair_from_seed(&[2; 32]).unwrap();
    let withdrawer = keypair_from_seed(&[3; 32]).unwrap();
    let vote = Pubkey::new_unique();

    let mut vote_data = VOTE_ACCOUNT.to_vec();
    vote_data[36..68].copy_from_slice(&withdrawer.pubkey().to_bytes());

    let mut test = ProgramTest::new("jito_tip_distribution", PROGRAM_ID, None);
    test.add_account(
        vote,
        Account {
            lamports: 1_000_000_000,
            data: vote_data,
            owner: vote::id(),
            ..Account::default()
        },
    );
    for key in [&node, &withdrawer] {
        test.add_account(
            key.pubkey(),
            Account::new(1_000_000_000, 0, &system_program::id()),
        );
    }
    let mut ctx = test.start_with_context().await;

    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = EPOCH;
    ctx.set_sysvar(&clock);

    let payer = ctx.payer.insecure_clone();
    let (config, bump) = config_pda();
    send(
        &mut ctx,
        Instruction {
            program_id: PROGRAM_ID,
            accounts: jito_tip_distribution::accounts::Initialize {
                config,
                system_program: system_program::id(),
                initializer: payer.pubkey(),
            }
            .to_account_metas(None),
            data: jito_tip_distribution::instruction::Initialize {
                authority: payer.pubkey(),
                expired_funds_account: payer.pubkey(),
                num_epochs_valid: 10,
                max_validator_commission_bps: 10_000,
                bump,
            }
            .data(),
        },
        &payer,
    )
    .await
    .unwrap();

    (ctx, vote, node, withdrawer)
}

/// A validator with no [TipDistributionAccount] to copy from can still create a payout
/// config. Once a TDA requires one, this is the only entry point for such a validator: the
/// permissionless path needs an existing TDA, so the two would otherwise deadlock.
#[tokio::test]
async fn test_withdrawer_bootstraps_payout_config_without_existing_tda() {
    let (mut ctx, vote, _node, withdrawer) = setup().await;

    let upload_authority = Pubkey::new_unique();
    send(
        &mut ctx,
        init_with_withdrawer_ix(
            &vote,
            &withdrawer.pubkey(),
            upload_authority,
            COMMISSION_BPS,
        ),
        &withdrawer,
    )
    .await
    .unwrap();

    let account = ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .unwrap();
    let payout_config =
        ValidatorPayoutConfig::try_deserialize(&mut account.data.as_slice()).unwrap();
    assert_eq!(payout_config.validator_vote_account, vote);
    assert_eq!(payout_config.merkle_root_upload_authority, upload_authority);
    assert_eq!(payout_config.validator_commission_bps, COMMISSION_BPS);
}

/// A hot key cannot bootstrap the config, which is what keeps a compromised identity from
/// choosing the payout terms.
#[tokio::test]
async fn test_non_withdrawer_cannot_bootstrap_payout_config() {
    let (mut ctx, vote, node, _withdrawer) = setup().await;

    assert!(send(
        &mut ctx,
        init_with_withdrawer_ix(&vote, &node.pubkey(), Pubkey::new_unique(), COMMISSION_BPS),
        &node,
    )
    .await
    .is_err());

    assert!(ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .is_none());
}

/// Commission is capped by the [Config] account on the bootstrap path too.
#[tokio::test]
async fn test_bootstrap_payout_config_rejects_commission_above_cap() {
    let (mut ctx, vote, _node, withdrawer) = setup().await;

    assert!(send(
        &mut ctx,
        init_with_withdrawer_ix(&vote, &withdrawer.pubkey(), Pubkey::new_unique(), 10_001),
        &withdrawer,
    )
    .await
    .is_err());

    assert!(ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .is_none());
}
