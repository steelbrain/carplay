//! The pairing agent: DisplayYesNo, auto-accepting.

use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::Arc;

use bluer::Adapter;
use bluer::agent::{Agent, ReqError, ReqResult};
use tokio::sync::broadcast;

use crate::{BluetoothEvent, IAP2_SERVICE_UUID, format_address};

type Reply = Pin<Box<dyn Future<Output = ReqResult<()>> + Send>>;

fn reply(result: ReqResult<()>) -> Reply {
    Box::pin(ready(result))
}

/// Builds the agent registered while a pairing window is open.
///
/// bluer derives the agent's IO capability from which handlers are set. Leaving
/// `request_pin_code` and `request_passkey` unset while setting `request_confirmation`
/// gives `DisplayYesNo`, so an iPhone (also DisplayYesNo) pairs by numeric comparison.
///
/// Requests for other adapters are rejected: the agent is the system default agent while
/// registered and must not auto-accept pairing on adapters it was not asked to manage.
pub(super) fn build(adapter: &Adapter, events: &broadcast::Sender<BluetoothEvent>) -> Agent {
    let name: Arc<str> = Arc::from(adapter.name());

    let request_confirmation = {
        let (name, events) = (name.clone(), events.clone());
        Box::new(move |req: bluer::agent::RequestConfirmation| {
            if *req.adapter != *name {
                return reply(Err(ReqError::Rejected));
            }
            let peer = req.device.0;
            tracing::info!(
                peer = %format_address(peer),
                passkey = %format_args!("{:06}", req.passkey),
                "auto-confirming Bluetooth pairing (numeric comparison)"
            );
            let _ = events.send(BluetoothEvent::PasskeyConfirmation {
                peer,
                passkey: req.passkey,
            });
            reply(Ok(()))
        }) as bluer::agent::RequestConfirmationFn
    };

    let request_authorization = {
        let name = name.clone();
        Box::new(move |req: bluer::agent::RequestAuthorization| {
            if *req.adapter != *name {
                return reply(Err(ReqError::Rejected));
            }
            tracing::info!(
                peer = %format_address(req.device.0),
                "auto-accepting Bluetooth pairing (just works)"
            );
            reply(Ok(()))
        }) as bluer::agent::RequestAuthorizationFn
    };

    let authorize_service = {
        let (name, adapter) = (name.clone(), adapter.clone());
        Box::new(move |req: bluer::agent::AuthorizeService| {
            if *req.adapter != *name {
                return reply(Err(ReqError::Rejected));
            }
            let peer = req.device;
            if req.service == IAP2_SERVICE_UUID {
                tracing::info!(peer = %peer, "authorizing iAP2 service");
                return reply(Ok(()));
            }
            // Other services (A2DP, HFP, ... registered by other programs) are allowed for
            // devices that already paired with this head unit, as a car would.
            let adapter = adapter.clone();
            Box::pin(async move {
                let paired = match adapter.device(peer) {
                    Ok(device) => device.is_paired().await.unwrap_or(false),
                    Err(_) => false,
                };
                if paired {
                    tracing::info!(peer = %peer, service = %req.service, "authorizing service");
                    Ok(())
                } else {
                    tracing::info!(
                        peer = %peer,
                        service = %req.service,
                        "rejecting service for unpaired device"
                    );
                    Err(ReqError::Rejected)
                }
            }) as Reply
        }) as bluer::agent::AuthorizeServiceFn
    };

    let display_passkey = {
        let (name, events) = (name.clone(), events.clone());
        Box::new(move |req: bluer::agent::DisplayPasskey| {
            if *req.adapter != *name {
                return reply(Err(ReqError::Rejected));
            }
            let peer = req.device.0;
            tracing::info!(
                peer = %format_address(peer),
                passkey = %format_args!("{:06}", req.passkey),
                entered = req.entered,
                "pairing: enter this passkey on the device"
            );
            let _ = events.send(BluetoothEvent::PasskeyDisplay {
                peer,
                passkey: req.passkey,
            });
            reply(Ok(()))
        }) as bluer::agent::DisplayPasskeyFn
    };

    let display_pin_code = {
        let name = name.clone();
        Box::new(move |req: bluer::agent::DisplayPinCode| {
            if *req.adapter != *name {
                return reply(Err(ReqError::Rejected));
            }
            tracing::info!(
                peer = %format_address(req.device.0),
                pin = %req.pincode,
                "pairing: enter this PIN on the device"
            );
            reply(Ok(()))
        }) as bluer::agent::DisplayPinCodeFn
    };

    Agent {
        request_default: true,
        request_confirmation: Some(request_confirmation),
        request_authorization: Some(request_authorization),
        authorize_service: Some(authorize_service),
        display_passkey: Some(display_passkey),
        display_pin_code: Some(display_pin_code),
        ..Agent::default()
    }
}
