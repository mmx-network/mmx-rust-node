"""Extract the signed transaction path from either supported C++ node layout."""


def transaction_reference(template, source):
    start = source.index('void Node::execute(\tstd::shared_ptr<const Transaction>')
    end = source.index('\nvoid Node::validate_diff_adjust', start)
    methods = source[start:end].replace('Node::', 'ReferenceNode::')
    return template.replace('// MMX_NATIVE_VALIDATION', methods)
