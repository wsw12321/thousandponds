import { expect, type Locator, type Page } from '@playwright/test'

export const combo = (scope: Page | Locator, name: string) =>
  scope.getByRole('combobox', { name, exact: true })

// Find the visible popup by role, including when it is portalled out of the form.
async function open(control: Locator) {
  await control.click()
  const list = control.page().getByRole('listbox')
  await expect(list).toBeVisible()
  return list
}

export async function choose(control: Locator, name: string | RegExp) {
  const list = await open(control)
  await list.getByRole('option', { name, exact: true }).click()
  await expect(list).toBeHidden()
}

export async function expectOptions(control: Locator, labels: (string | RegExp)[]) {
  const list = await open(control)
  await expect(list.getByRole('option')).toHaveText(labels)
  await control.page().keyboard.press('Escape')
  await expect(list).toBeHidden()
  await expect(control).toBeFocused()
}
