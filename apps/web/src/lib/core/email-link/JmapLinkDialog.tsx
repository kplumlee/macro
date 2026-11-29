import { toast } from '@core/component/Toast/Toast';
import { invalidateEmailLinks } from '@queries/email/link';
import { emailClient } from '@service-email/client';
import {
  Button,
  Dialog,
  Input,
  type ManagedDialogProps,
  openDialog,
  Panel,
} from '@ui';
import { createSignal, type Owner, Show } from 'solid-js';

/**
 * Credential form for linking a Stalwart / JMAP mailbox (no OAuth). Collects a
 * server URL, mailbox address and app password, posts them to
 * `POST /email/links/jmap`, and on success invalidates the inbox list so the
 * new mailbox appears. The secret is sent once; the backend stores it and
 * never returns it.
 */
export function JmapLinkDialog(props: ManagedDialogProps) {
  const [serverUrl, setServerUrl] = createSignal('https://mail.rvnops.io');
  const [email, setEmail] = createSignal('');
  const [secret, setSecret] = createSignal('');
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();

  const canSubmit = () =>
    !pending() &&
    serverUrl().trim().length > 0 &&
    email().trim().length > 0 &&
    secret().length > 0;

  const submit = async (event: Event) => {
    event.preventDefault();
    if (!canSubmit()) return;
    setPending(true);
    setError(undefined);
    const result = await emailClient.connectJmap({
      server_url: serverUrl().trim(),
      email: email().trim(),
      secret: secret(),
      auth_method: 'basic',
    });
    setPending(false);
    if (result.isErr()) {
      setError(result.error[0]?.message ?? 'Could not connect that mailbox.');
      return;
    }
    invalidateEmailLinks();
    toast.success('Mailbox connected. Syncing will begin shortly.');
    props.onOpenChange(false);
  };

  return (
    <Dialog
      open={props.open}
      onOpenChange={props.onOpenChange}
      position="center"
      class="w-120 max-w-[calc(100vw-2rem)]"
    >
      <Panel depth={2} class="rounded-xl">
        <Panel.Header class="px-6">
          <Dialog.Title class="text-ink text-sm font-semibold">
            Connect other mail (Stalwart / JMAP)
          </Dialog.Title>
        </Panel.Header>
        <form onSubmit={submit}>
          <Panel.Body class="p-6 font-sans flex flex-col gap-3">
            <Dialog.Description class="text-ink-muted text-sm/tight">
              Connect a JMAP mailbox, such as a Stalwart server, with its address
              and an app password. Macro stores the password securely and never
              shows it again.
            </Dialog.Description>
            <label class="text-ink flex flex-col gap-1 text-sm">
              Server URL
              <Input
                type="url"
                value={serverUrl()}
                onInput={(event) => setServerUrl(event.currentTarget.value)}
                placeholder="https://mail.your-server"
                autocomplete="off"
                disabled={pending()}
                required
              />
            </label>
            <label class="text-ink flex flex-col gap-1 text-sm">
              Mailbox address
              <Input
                type="email"
                value={email()}
                onInput={(event) => setEmail(event.currentTarget.value)}
                placeholder="Your mailbox address"
                autocomplete="username"
                disabled={pending()}
                required
              />
            </label>
            <label class="text-ink flex flex-col gap-1 text-sm">
              App password or API key
              <Input
                type="password"
                value={secret()}
                onInput={(event) => setSecret(event.currentTarget.value)}
                placeholder="App password or API key"
                autocomplete="current-password"
                disabled={pending()}
                required
              />
            </label>
            <Show when={error()}>
              {(message) => (
                <p class="text-red text-sm/tight" role="alert">
                  {message()}
                </p>
              )}
            </Show>
            <Button type="submit" variant="primary" disabled={!canSubmit()}>
              {pending() ? 'Connecting...' : 'Connect mailbox'}
            </Button>
            <Button
              type="button"
              variant="ghost"
              disabled={pending()}
              onClick={() => props.onOpenChange(false)}
            >
              Cancel
            </Button>
          </Panel.Body>
        </form>
      </Panel>
    </Dialog>
  );
}

/** Opens the JMAP credential dialog, inheriting the caller's Solid owner. */
export function openJmapLinkDialog(owner: Owner | null) {
  return openDialog(JmapLinkDialog, {}, { owner });
}
