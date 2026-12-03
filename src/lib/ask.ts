/**
 * Ask the user to confirm. Use this, not `confirm()`: the dialog plugin
 * replaces window.confirm with an async version whose Promise is always
 * truthy, so `confirm(...) && act()` acts even on Cancel.
 */
export async function ask(message: string): Promise<boolean> {
  return Boolean(await (window.confirm as (m: string) => boolean | Promise<boolean>)(message));
}
