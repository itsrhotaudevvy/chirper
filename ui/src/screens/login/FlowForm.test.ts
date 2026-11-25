// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import FlowForm from './FlowForm.svelte';
import { fieldView, type FieldView } from './loginView';

/*
 * The SMS permission step: one button field and no Continue. Pressing the button submits the form
 * with the button's value set to "1".
 */

const allow = fieldView({
  id: 'allow',
  name: 'Allow SMS access',
  type: 'button',
  description: 'Read and send text messages.',
  options: [],
  pattern: '',
});
const name = fieldView({ id: 'name', name: 'Name', type: 'text', description: '', options: [], pattern: '' });

let host: HTMLElement | undefined;
let instance: ReturnType<typeof mount> | undefined;

afterEach(() => {
  if (instance) unmount(instance);
  host?.remove();
  instance = undefined;
  host = undefined;
});

function render(fields: readonly FieldView[], options: { busy?: boolean; onsubmit?: (values: Record<string, string>) => void } = {}): void {
  host = document.createElement('div');
  document.body.append(host);
  instance = mount(FlowForm, {
    target: host,
    props: { fields, network: 'sms', busy: options.busy ?? false, onsubmit: options.onsubmit ?? (() => {}) },
  });
  flushSync();
}

function buttons(): HTMLButtonElement[] {
  return [...(host?.querySelectorAll('button') ?? [])];
}

describe('FlowForm', () => {
  it('renders a button field as one action with no text input, and no Continue', () => {
    render([allow]);
    expect(host?.querySelector('input')).toBeNull();
    expect(buttons().map((b) => b.textContent?.trim())).toEqual(['Allow SMS access']);
    expect(host?.textContent).toContain('Read and send text messages.');
  });

  it('submits through the button with the field value set to "1"', () => {
    const onsubmit = vi.fn();
    render([allow], { onsubmit });
    buttons()[0]?.click();
    expect(onsubmit).toHaveBeenCalledTimes(1);
    expect(onsubmit).toHaveBeenCalledWith({ allow: '1' });
  });

  it('sends the other fields too when a button is pressed in a mixed step', () => {
    const onsubmit = vi.fn();
    render([name, allow], { onsubmit });
    const input = host?.querySelector('input');
    if (!input) throw new Error('the text field is missing');
    input.value = 'Ada';
    input.dispatchEvent(new Event('input'));
    expect(buttons().map((b) => b.textContent?.trim())).toEqual(['Allow SMS access', 'Continue']);
    buttons()[0]?.click();
    expect(onsubmit).toHaveBeenCalledWith({ name: 'Ada', allow: '1' });
  });

  it('shows the button disabled and waiting while busy, and does not submit', () => {
    const onsubmit = vi.fn();
    render([allow], { busy: true, onsubmit });
    const [button] = buttons();
    expect(button?.disabled).toBe(true);
    expect(button?.textContent?.trim()).toBe('Waiting…');
    button?.click();
    expect(onsubmit).not.toHaveBeenCalled();
  });
});
