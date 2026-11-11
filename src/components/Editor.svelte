<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { EditorView, keymap, lineNumbers, highlightActiveLineGutter, highlightSpecialChars, drawSelection, dropCursor, rectangularSelection, crosshairCursor, highlightActiveLine } from '@codemirror/view';
  import { EditorState, Compartment } from '@codemirror/state';
  import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
  import { syntaxHighlighting, defaultHighlightStyle, indentOnInput, bracketMatching, foldGutter, foldKeymap } from '@codemirror/language';
  import { oneDark } from '@codemirror/theme-one-dark';
  import { javascript } from '@codemirror/lang-javascript';
  import { markdown } from '@codemirror/lang-markdown';

  let {
    content = '',
    filePath = '',
    onSave,
    onChange,
  }: {
    content: string;
    filePath: string;
    onSave?: (newContent: string) => void;
    onChange?: (newContent: string) => void;
  } = $props();

  let editorContainer: HTMLDivElement;
  let view: EditorView | null = null;
  const languageCompartment = new Compartment();

  function getLanguageExtension(path: string) {
    const ext = path.split('.').pop()?.toLowerCase();
    if (ext === 'js' || ext === 'ts' || ext === 'svelte' || ext === 'json') {
      return javascript({ typescript: true });
    }
    if (ext === 'md') {
      return markdown();
    }
    return [];
  }

  onMount(() => {
    const saveKeymap = keymap.of([
      {
        key: 'Mod-s',
        run: (v) => {
          if (onSave) {
            onSave(v.state.doc.toString());
          }
          return true;
        },
      },
      indentWithTab,
    ]);

    const state = EditorState.create({
      doc: content,
      extensions: [
        lineNumbers(),
        highlightActiveLineGutter(),
        highlightSpecialChars(),
        history(),
        foldGutter(),
        drawSelection(),
        dropCursor(),
        EditorState.allowMultipleSelections.of(true),
        indentOnInput(),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        bracketMatching(),
        rectangularSelection(),
        crosshairCursor(),
        highlightActiveLine(),
        oneDark,
        languageCompartment.of(getLanguageExtension(filePath)),
        keymap.of([...defaultKeymap, ...historyKeymap, ...foldKeymap]),
        saveKeymap,
        EditorView.updateListener.of((update) => {
          if (update.docChanged && onChange) {
            onChange(update.state.doc.toString());
          }
        }),
      ],
    });

    view = new EditorView({
      state,
      parent: editorContainer,
    });
  });

  $effect(() => {
    // When filePath changes, update language extension
    if (view && filePath) {
      view.dispatch({
        effects: languageCompartment.reconfigure(getLanguageExtension(filePath)),
      });
    }
  });

  $effect(() => {
    // When external content updates and is different from editor doc
    if (view && content !== view.state.doc.toString()) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: content },
      });
    }
  });

  onDestroy(() => {
    view?.destroy();
  });
</script>

<div class="editor-wrapper" bind:this={editorContainer}></div>

<style>
  .editor-wrapper {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: var(--bg-surface);
  }

  :global(.cm-editor) {
    height: 100%;
    font-family: var(--font-mono);
    font-size: 13px;
  }

  :global(.cm-scroller) {
    overflow: auto;
    font-family: inherit;
  }

  :global(.cm-gutters) {
    background-color: var(--bg-panel) !important;
    color: var(--text-faint) !important;
    border-right: 1px solid var(--border-subtle) !important;
  }

  :global(.cm-activeLineGutter) {
    background-color: var(--bg-hover) !important;
    color: var(--text-main) !important;
  }
</style>
