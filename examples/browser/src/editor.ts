import { json } from '@codemirror/lang-json';
import { oneDark } from '@codemirror/theme-one-dark';
import { basicSetup, EditorView } from 'codemirror';

const theme = EditorView.theme({
  '&': { height: '100%', fontSize: '12px', backgroundColor: '#0b1113' },
  '&.cm-focused': { outline: 'none' },
  '.cm-gutters': { backgroundColor: '#0b1113' },
  '.cm-scroller': { fontFamily: 'ui-monospace, monospace', lineHeight: '1.6' },
}, { dark: true });

/** A JSON editor in `parent`. `onInput` receives the text the user changes, not the text set through `setText`. */
export function createEditor(parent: HTMLElement, onInput: (text: string) => void) {
  let setting = false;
  const view = new EditorView({
    parent,
    extensions: [
      theme, basicSetup, json(), oneDark, EditorView.lineWrapping,
      EditorView.contentAttributes.of({ 'aria-label': 'Style JSON' }),
      EditorView.updateListener.of(update => { if (update.docChanged && !setting) onInput(update.state.doc.toString()); }),
    ],
  });
  return {
    setText(text: string) {
      setting = true;
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text }, selection: { anchor: 0 }, scrollIntoView: true });
      setting = false;
    },
  };
}
