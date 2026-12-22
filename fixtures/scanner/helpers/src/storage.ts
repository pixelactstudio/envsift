export const getItem = (name: string) => localStorage.getItem(name) ?? environment(name)
